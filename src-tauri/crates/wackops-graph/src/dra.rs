//! Counts the GPUs that Dynamic Resource Allocation (DRA) hands out, and adds them to the Nodes and
//! Pods in the same form as the ones of a device plugin.

use crate::gpu::{NODE_SETUP_SECONDS, active_pod, is_marked, runs_plugin};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use wackops_domain::{
    ClaimedDevice, Counters, Device, DeviceAsk, DeviceClaim, DeviceClass, DevicePick, DeviceSlice,
    DeviceTaint, GpuCounts, GpuFacts, GpuUnit, HeldDevice, NodeDevices, PodGpuFacts,
    ResourceSummary,
};

/// Whether one of the ResourceSlices has GPUs.
pub fn offers_gpus(slices: &[ResourceSummary]) -> bool {
    slices
        .iter()
        .any(|s| matches!(&s.gpu, Some(GpuFacts::DeviceSlice(slice)) if !slice.devices.is_empty()))
}

/// Whether a Pod that did not end uses ResourceClaims, for GPUs or for other devices.
pub fn uses_claims(pods: &[ResourceSummary]) -> bool {
    pods.iter()
        .any(|pod| active_pod(pod).is_some_and(|facts| !facts.claims.is_empty()))
}

/// Whether this Pod or workload may get GPUs in a way that only DRA objects show.
pub(crate) fn may_use_devices(object: &ResourceSummary) -> bool {
    match &object.gpu {
        Some(GpuFacts::Pod(facts)) => !facts.claims.is_empty() || !facts.other_requests.is_empty(),
        Some(GpuFacts::Template { other_requests, .. }) => !other_requests.is_empty(),
        _ => false,
    }
}

/// Whether the claims of these Pods have GPUs or may ask for some. Claims can also be for network
/// cards and other devices. `objects` are the ResourceClaims and DeviceClasses of the cluster.
pub fn claims_gpus(pods: &[ResourceSummary], objects: &[ResourceSummary]) -> bool {
    let mut claims = HashMap::new();
    let mut classes = HashMap::new();
    for object in objects {
        let target = &object.resource_ref;
        match &object.gpu {
            Some(GpuFacts::DeviceClaim(claim)) => {
                claims.insert((&target.namespace, &target.name), claim);
            }
            facts if target.kind == "DeviceClass" => {
                let is_other = matches!(facts, Some(GpuFacts::OtherDeviceClass));
                classes.insert(&target.name, !is_other);
            }
            _ => {}
        }
    }
    let is_for_gpus = |claim: &DeviceClaim| {
        // The condition of a class that is gone or could not be read is not known
        let is_for_gpus = |class| classes.get(class).copied().unwrap_or(true);
        let asks = claim.asks.iter();
        let mut wanted = asks.flat_map(|a| a.other_classes.iter().chain([&a.class]));
        // What an allocated claim has is known
        !claim.devices.is_empty() || (!claim.is_allocated && wanted.any(is_for_gpus))
    };
    pods.iter().any(|pod| {
        let namespace = &pod.resource_ref.namespace;
        let mut used = active_pod(pod).into_iter().flat_map(|facts| &facts.claims);
        used.any(|c| {
            claims
                .get(&(namespace, &c.name))
                .is_none_or(|c| is_for_gpus(c))
        })
    })
}

/// Whether a Pod waits for a GPU of a kind that no Node itself reports, so DRA may offer it.
pub fn waits_for_devices(nodes: &[ResourceSummary], pods: &[ResourceSummary]) -> bool {
    let waiting = pods.iter().filter(|pod| pod.node_name.is_none());
    let mut wanted = waiting
        .filter_map(active_pod)
        .flat_map(|facts| facts.requests.keys());
    wanted.any(|resource| !is_offered(nodes, resource))
}

/// Whether a Node seems to have GPUs but offers none, as after a move from a plugin to DRA.
pub fn hides_gpus(node: &ResourceSummary, pods: &[ResourceSummary]) -> bool {
    let offers_none = !offers_any_gpu(std::slice::from_ref(node));
    let is_new = node.age_seconds.is_some_and(|age| age < NODE_SETUP_SECONDS);
    // Without the Pods, nobody knows if a plugin runs there, which is then the likely reason
    offers_none && is_marked(node) && !is_new && !pods.is_empty() && !runs_plugin(node, pods)
}

/// Whether a Node itself reports this resource, as with a device plugin.
pub fn is_offered(nodes: &[ResourceSummary], resource: &str) -> bool {
    nodes.iter().any(|node| {
        matches!(&node.gpu, Some(GpuFacts::Node { capacity, .. }) if offers(capacity, resource))
    })
}

pub fn offers_any_gpu(nodes: &[ResourceSummary]) -> bool {
    nodes.iter().any(
        |node| matches!(&node.gpu, Some(GpuFacts::Node { capacity, .. }) if capacity.values().any(|count| *count > 0)),
    )
}

/// Without these, a GPU can be free that WackOps does not know. Taint rules only take GPUs away.
pub(crate) fn kinds_that_hide_gpus(unread: &[String]) -> Vec<&str> {
    let kinds = unread.iter().map(String::as_str);
    kinds.filter(|kind| *kind != "DeviceTaintRules").collect()
}

/// What of the DRA objects could not be read.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct DeviceGaps {
    /// Any node may offer more GPUs.
    pub slices: bool,
    /// Only the nodes of `hides_gpus` may.
    pub some_slices: bool,
    pub claims: bool,
}

/// Adds GPUs from DRA. `pods` can also be workloads. `objects` are the ResourceSlices,
/// ResourceClaims, DeviceClasses and DeviceTaintRules of the cluster.
pub fn add_devices(
    nodes: &mut [ResourceSummary],
    pods: &mut [ResourceSummary],
    objects: &[ResourceSummary],
    gaps: DeviceGaps,
) {
    let inventory = Inventory::new(objects);
    for node in nodes {
        let is_unknown = gaps.slices || (gaps.some_slices && hides_gpus(node, pods));
        let Some(GpuFacts::Node {
            capacity,
            allocatable,
            devices,
        }) = &mut node.gpu
        else {
            continue;
        };
        if is_unknown {
            *devices = Some(NodeDevices {
                is_unknown: true,
                ..Default::default()
            });
            continue;
        }
        // The kubelet keeps the capacity for some minutes after a plugin stopped
        let plugin = allocatable.clone();
        let Some((counts, mut found)) = inventory.describe_node(&node.resource_ref.name, &plugin)
        else {
            continue;
        };
        found.replaced_plugin = inventory.replaces_plugin(&node.resource_ref.name, capacity);
        if !found.has_plugin && !counts.is_empty() {
            // The driver offers the same GPUs, maybe by other names
            let is_old = |resource: &String| {
                !offers(&plugin, resource)
                    && inventory
                        .replaces_plugin(&node.resource_ref.name, &[(resource.clone(), 0)].into())
            };
            capacity.retain(|resource, _| !is_old(resource));
            allocatable.retain(|resource, _| !is_old(resource));
        }
        for (resource, count) in counts {
            if !offers(&plugin, &resource) {
                capacity.insert(resource.clone(), count.all);
                allocatable.insert(resource, count.usable);
            }
        }
        found.held = found.held.filter(|_| !gaps.claims);
        *devices = Some(found);
    }
    for pod in pods {
        inventory.add_to_pod(pod);
    }
}

fn offers(counts: &GpuCounts, resource: &str) -> bool {
    counts.get(resource).is_some_and(|count| *count > 0)
}

/// Whether the device plugin of the same vendor offers GPUs. It knows nothing of the driver, so
/// both offer the same ones.
fn has_plugin_of(driver: &str, plugin: &GpuCounts) -> bool {
    let mut offered = plugin.iter().filter(|(_, count)| **count > 0);
    offered.any(|(resource, _)| is_of_vendor(driver, resource))
}

fn is_of_vendor(driver: &str, resource: &str) -> bool {
    let vendor = resource.split('/').next().unwrap_or_default();
    let rest = driver.strip_suffix(vendor);
    rest.is_some_and(|rest| rest.is_empty() || rest.ends_with('.'))
}

/// How many of one resource a node has.
#[derive(Default)]
struct Count {
    all: i64,
    /// What Pods hold or can get. A taint keeps new Pods from the rest.
    usable: i64,
    held: i64,
}

type DeviceId<'a> = (&'a str, &'a str, &'a str);
type PoolId<'a> = (&'a str, &'a str);

struct Inventory<'a> {
    pools: BTreeMap<PoolId<'a>, Vec<&'a DeviceSlice>>,
    by_node: HashMap<&'a str, Vec<(&'a DeviceSlice, &'a Device)>>,
    /// While a driver writes a new generation of a pool, nobody can tell what it offers.
    incomplete: BTreeSet<PoolId<'a>>,
    incomplete_nodes: HashSet<&'a str>,
    /// By namespace and name.
    claims: HashMap<(&'a str, &'a str), &'a DeviceClaim>,
    classes: BTreeMap<&'a str, &'a DeviceClass>,
    taints: Vec<&'a DeviceTaint>,
    /// How often claims hold each device, and what they use of a shared one.
    held: HashMap<DeviceId<'a>, Vec<&'a ClaimedDevice>>,
}

fn id_of(claimed: &ClaimedDevice) -> DeviceId<'_> {
    (&claimed.driver, &claimed.pool, &claimed.device)
}

impl<'a> Inventory<'a> {
    fn new(objects: &'a [ResourceSummary]) -> Self {
        let mut pools: BTreeMap<PoolId<'_>, Vec<&DeviceSlice>> = BTreeMap::new();
        let mut claims = HashMap::new();
        let mut classes = BTreeMap::new();
        let mut taints = Vec::new();
        for object in objects {
            let target = &object.resource_ref;
            match &object.gpu {
                Some(GpuFacts::DeviceSlice(slice)) => {
                    let pool = (slice.driver.as_str(), slice.pool.as_str());
                    pools.entry(pool).or_default().push(slice);
                }
                Some(GpuFacts::DeviceClaim(claim)) => {
                    let namespace = target.namespace.as_deref().unwrap_or_default();
                    claims.insert((namespace, target.name.as_str()), claim);
                }
                Some(GpuFacts::DeviceClass(class)) => {
                    classes.insert(target.name.as_str(), class);
                }
                Some(GpuFacts::DeviceTaint(taint)) => taints.push(taint),
                _ => {}
            }
        }
        let mut incomplete = BTreeSet::new();
        for (pool, slices) in &mut pools {
            let newest = slices.iter().map(|s| s.generation).max();
            slices.retain(|s| Some(s.generation) == newest);
            if slices.iter().any(|s| s.slice_count > slices.len()) {
                incomplete.insert(*pool);
            }
        }
        let mut by_node: HashMap<&str, Vec<_>> = HashMap::new();
        let mut incomplete_nodes = HashSet::new();
        for (pool, slices) in &pools {
            for slice in slices {
                let nodes = slice.devices.iter().map(|d| d.node.as_str());
                if incomplete.contains(pool) {
                    incomplete_nodes.extend(nodes.chain(slice.node.as_deref()));
                }
                for device in &slice.devices {
                    let of_node = by_node.entry(device.node.as_str()).or_default();
                    of_node.push((*slice, device));
                }
            }
        }
        let mut held: HashMap<DeviceId<'_>, Vec<&ClaimedDevice>> = HashMap::new();
        for device in claims.values().flat_map(|c: &&DeviceClaim| &c.devices) {
            held.entry(id_of(device)).or_default().push(device);
        }
        Self {
            pools,
            by_node,
            incomplete,
            incomplete_nodes,
            claims,
            classes,
            taints,
            held,
        }
    }

    /// The name that Pods can use to ask for a whole GPU of the driver, or the driver itself.
    fn whole(&self, driver: &str) -> String {
        let main = self.classes.get(driver).filter(|c| c.driver == driver);
        let main = main.and_then(|class| class.extended_resource.as_deref());
        let others = self.classes.values().filter(|c| c.driver == driver);
        let mut others = others.filter_map(|c| c.extended_resource.as_deref());
        main.or_else(|| others.find(|name| name.ends_with("/gpu")))
            .unwrap_or(driver)
            .to_string()
    }

    fn resource(&self, driver: &str, device: &Device) -> String {
        let size = device.profile.as_ref().map(|size| {
            // The device plugin of NVIDIA has the same names
            let is_mig = driver.ends_with("nvidia.com") && device.unit != GpuUnit::Gpu;
            let prefix = if is_mig { "mig-" } else { "" };
            format!("{driver}/{prefix}{size}")
        });
        match (device.unit, size) {
            (GpuUnit::Gpu, None) => self.whole(driver),
            (GpuUnit::Share, Some(size)) => format!("{size}.shared"),
            (GpuUnit::Share, None) => format!("{driver}/gpu.shared"),
            (GpuUnit::Gpu | GpuUnit::Partition, Some(size)) => size,
            (GpuUnit::Partition, None) => format!("{driver}/partition"),
        }
    }

    fn is_tainted(&self, slice: &DeviceSlice, device: &Device) -> bool {
        let fits = |wanted: &Option<String>, name: &str| wanted.as_ref().is_none_or(|w| w == name);
        device.tainted
            || self.taints.iter().any(|taint| {
                fits(&taint.driver, &slice.driver)
                    && fits(&taint.pool, &slice.pool)
                    && fits(&taint.device, &device.name)
            })
    }

    /// Whether a driver on the node is of the same vendor as one of these resources of a plugin.
    fn replaces_plugin(&self, node: &str, resources: &GpuCounts) -> bool {
        let devices = self.by_node.get(node).into_iter().flatten();
        let mut drivers = devices.map(|(slice, _)| &slice.driver);
        drivers.any(|driver| resources.keys().any(|r| is_of_vendor(driver, r)))
    }

    fn describe_node(
        &self,
        node: &str,
        plugin: &GpuCounts,
    ) -> Option<(BTreeMap<String, Count>, NodeDevices)> {
        let is_unknown = self.incomplete_nodes.contains(node);
        let all = self.by_node.get(node).map_or(&[][..], Vec::as_slice);
        if all.is_empty() && !is_unknown {
            return None;
        }
        let mut of_pool: BTreeMap<PoolId<'_>, Vec<PoolDevice<'_>>> = BTreeMap::new();
        for (slice, device) in all {
            let (driver, pool) = (slice.driver.as_str(), slice.pool.as_str());
            let holders = self.held.get(&(driver, pool, device.name.as_str()));
            of_pool.entry((driver, pool)).or_default().push(PoolDevice {
                device,
                resource: self.resource(driver, device),
                holders: holders.map_or(&[], Vec::as_slice),
                is_tainted: self.is_tainted(slice, device),
            });
        }
        let mut has_plugin = false;
        let mut counts: BTreeMap<String, Count> = BTreeMap::new();
        let mut units = BTreeMap::new();
        for (pool, devices) in of_pool {
            if self.incomplete.contains(&pool) {
                continue;
            }
            let slices = self.pools[&pool].iter();
            let counters = slices.flat_map(|s| s.counters.clone()).collect();
            let plugin_offers_them = has_plugin_of(pool.0, plugin);
            has_plugin |= plugin_offers_them;
            for (resource, unit, count) in count_pool(devices, counters) {
                let total = counts.entry(resource.clone()).or_default();
                total.held += count.held;
                if plugin_offers_them {
                    total.all += count.held;
                    total.usable += count.held;
                } else {
                    total.all += count.all;
                    total.usable += count.usable;
                }
                if !offers(plugin, &resource) {
                    units.insert(resource, unit);
                }
            }
        }
        counts.retain(|_, count| count.all > 0);
        let gpus: Option<BTreeSet<_>> = all
            .iter()
            .map(|(s, d)| Some((&s.driver, &s.pool, d.gpu.as_ref()?)))
            .collect();
        let first =
            |of: fn(&Device) -> &Option<String>| all.iter().find_map(|(_, d)| of(d).clone());
        let models: BTreeSet<&str> = all.iter().filter_map(|(_, d)| d.model.as_deref()).collect();
        let models: Vec<&str> = models.into_iter().collect();
        let mut whole = all.iter().filter(|(_, d)| d.profile.is_none());
        let devices = NodeDevices {
            is_unknown,
            has_plugin,
            replaced_plugin: false,
            held: Some(counts.iter().map(|(r, c)| (r.clone(), c.held)).collect()),
            units,
            gpu_count: gpus.map(|gpus| gpus.len() as i64).filter(|n| *n > 0),
            model: (!models.is_empty()).then(|| models.join(" + ")),
            memory_mib: whole
                .find(|(_, d)| d.unit != GpuUnit::Partition)
                .and_then(|(_, d)| d.memory_mib),
            driver_version: first(|d| &d.driver_version),
            cuda_version: first(|d| &d.cuda_version),
        };
        Some((counts, devices))
    }

    fn add_to_pod(&self, pod: &mut ResourceSummary) {
        let namespace = pod.resource_ref.namespace.as_deref().unwrap_or_default();
        let facts = match &mut pod.gpu {
            Some(GpuFacts::Pod(facts)) => facts,
            Some(GpuFacts::Template {
                requests,
                other_requests,
                is_selective,
                ..
            }) => {
                let mut resolved = GpuCounts::new();
                for (name, count) in std::mem::take(requests) {
                    let (resource, has_conditions) =
                        self.resource_by_class(&name).unwrap_or((name, false));
                    *is_selective |= has_conditions;
                    add(&mut resolved, resource, count);
                }
                for (name, count) in std::mem::take(other_requests) {
                    if let Some((resource, has_conditions)) = self.resource_by_class(&name) {
                        *is_selective |= has_conditions;
                        add(&mut resolved, resource, count);
                    }
                }
                *requests = resolved;
                return;
            }
            _ => return,
        };
        let has_node = pod.node_name.is_some();
        for used in &facts.claims {
            let Some(claim) = self.claims.get(&(namespace, used.name.as_str())) else {
                continue;
            };
            let asks = claim.asks.iter().filter_map(|ask| {
                let class = self.classes.get(ask.class.as_str())?;
                Some((self.asked_for(ask, class), ask.count))
            });
            let asks: Vec<_> = asks.collect();
            let mut counts = GpuCounts::new();
            if claim.devices.is_empty() {
                // Kubernetes makes the other claims only after it found a node
                for ((resource, _), count) in asks.iter().filter(|_| !has_node) {
                    add(&mut counts, resource.clone(), *count);
                }
            } else {
                for resource in &used.stands_for {
                    facts.requests.remove(resource);
                }
            }
            let uid = &pod.resource_ref.uid;
            let other_pods = claim.pods.iter().filter(|p| *p != uid).count();
            for claimed in &claim.devices {
                let found = self.find(claimed);
                let (resource, is_tainted) = match found {
                    Some((slice, device)) => (
                        self.resource(&claimed.driver, device),
                        self.is_tainted(slice, device),
                    ),
                    // The driver stopped, or the GPU is gone
                    None => (self.whole(&claimed.driver), false),
                };
                add(&mut counts, resource.clone(), 1);
                facts.devices.push(HeldDevice {
                    name: claimed.device.clone(),
                    resource,
                    claim: used.name.clone(),
                    other_pods,
                    is_tainted,
                    is_gone: found.is_none(),
                });
            }
            if !counts.is_empty() {
                facts.is_selective |= asks.iter().any(|((_, is_selective), _)| *is_selective);
                for (resource, count) in &counts {
                    add(&mut facts.requests, resource.clone(), *count);
                }
                facts.claimed.insert(used.name.clone(), counts);
            }
        }
        if !has_node {
            self.resolve_requests(facts);
        }
    }

    /// A Pod without a node only has the names of the resources that it asks for.
    fn resolve_requests(&self, facts: &mut PodGpuFacts) {
        let has_claim = |facts: &PodGpuFacts, name: &str| {
            let mut claims = facts.claims.iter();
            claims.any(|c| c.stands_for.iter().any(|r| r == name))
        };
        for name in facts.requests.keys().cloned().collect::<Vec<_>>() {
            let is_from_claim = facts.claimed.values().any(|c| c.contains_key(&name));
            if !is_from_claim && let Some((resource, is_selective)) = self.resource_by_class(&name)
            {
                facts.is_selective |= is_selective || resource != name;
            }
        }
        for (name, count) in std::mem::take(&mut facts.other_requests) {
            if let Some((resource, is_selective)) = self.resource_by_class(&name)
                && !has_claim(facts, &name)
            {
                facts.is_selective |= is_selective;
                add(&mut facts.requests, resource, count);
            }
        }
    }

    /// What a resource stands for that a DeviceClass names, as in `asked_for`.
    fn resource_by_class(&self, name: &str) -> Option<(String, bool)> {
        let (_, class) = self.classes.iter().find(|(class_name, class)| {
            class.extended_resource.as_deref() == Some(name)
                || name.strip_prefix("deviceclass.resource.kubernetes.io/") == Some(class_name)
        })?;
        Some(match self.is_for_whole_gpus(class) {
            true => (self.whole(&class.driver), false),
            false => (name.to_string(), true),
        })
    }

    /// The resource that the request stands for, and whether conditions limit it that WackOps does
    /// not evaluate.
    fn asked_for(&self, ask: &DeviceAsk, class: &DeviceClass) -> (String, bool) {
        match self.is_for_whole_gpus(class) && !ask.is_selective {
            true => (self.whole(&class.driver), false),
            false => (ask.class.clone(), true),
        }
    }

    /// Whether Pods that use the class can get every whole GPU of the driver, and nothing else.
    fn is_for_whole_gpus(&self, class: &DeviceClass) -> bool {
        let pools = self.pools.iter().filter(|((d, _), _)| *d == class.driver);
        let mut units = pools.flat_map(|(_, slices)| slices.iter().flat_map(|s| &s.devices));
        match class.picks {
            DevicePick::Any => units.all(|d| d.unit == GpuUnit::Gpu && d.profile.is_none()),
            DevicePick::WholeGpus => units.all(|d| d.unit != GpuUnit::Share),
            DevicePick::Certain => false,
        }
    }

    fn find(&self, claimed: &ClaimedDevice) -> Option<(&'a DeviceSlice, &'a Device)> {
        let pool = self.pools.get(&(&claimed.driver, &claimed.pool))?;
        pool.iter().find_map(|slice| {
            let device = slice.devices.iter().find(|d| d.name == claimed.device)?;
            Some((*slice, device))
        })
    }
}

fn add(counts: &mut GpuCounts, resource: String, count: i64) {
    let total = counts.entry(resource).or_default();
    *total = total.saturating_add(count);
}

struct PoolDevice<'a> {
    device: &'a Device,
    resource: String,
    holders: &'a [&'a ClaimedDevice],
    is_tainted: bool,
}

/// Counts what claims hold, and then what still fits next to it. A driver can offer one GPU as a
/// whole and in many parts, so the number of devices says little.
fn count_pool(
    mut devices: Vec<PoolDevice<'_>>,
    mut left: Counters,
) -> Vec<(String, GpuUnit, Count)> {
    let mut sizes_in_use = BTreeSet::new();
    for found in devices.iter().filter(|d| !d.holders.is_empty()) {
        for (counter, amount) in &found.device.uses {
            *left.entry(counter.clone()).or_default() -= amount;
        }
        sizes_in_use.insert((found.device.gpu.clone(), found.resource.clone()));
    }
    // A GPU stays whole if nobody uses it. The rest of a split one most likely becomes more parts
    // of the size that it already has.
    devices.sort_by_cached_key(|d| {
        let size = (d.device.gpu.clone(), d.resource.clone());
        let parts = match d.device.unit {
            GpuUnit::Gpu => 0,
            GpuUnit::Share => 1,
            GpuUnit::Partition => 2,
        };
        (
            d.holders.is_empty(),
            d.is_tainted,
            parts,
            !sizes_in_use.contains(&size),
            -d.device.memory_mib.unwrap_or(0),
            d.device.name.clone(),
        )
    });
    let mut listed_twice = HashSet::new();
    let mut counts = BTreeMap::new();
    for found in devices {
        let device = found.device;
        let held = match device.unit {
            GpuUnit::Share => found.holders.len() as i64,
            _ => i64::from(!found.holders.is_empty()),
        };
        // Without counters, the driver does not say which devices exclude each other
        let is_new = device.unit != GpuUnit::Gpu
            || !device.uses.is_empty()
            || listed_twice.insert(device.gpu.clone());
        let free = if held > 0 {
            device.unit == GpuUnit::Share && has_room(&found)
        } else {
            let fits = |(counter, amount): (&(String, String), &i64)| {
                *amount == 0 || left.get(counter).is_some_and(|left| left >= amount)
            };
            let fits = is_new && device.uses.iter().all(fits);
            if fits {
                for (counter, amount) in &device.uses {
                    *left.entry(counter.clone()).or_default() -= amount;
                }
            }
            fits
        };
        let free = i64::from(free);
        if free + held == 0 {
            continue;
        }
        let (_, count) = counts
            .entry(found.resource)
            .or_insert_with(|| (device.unit, Count::default()));
        count.all += free + held;
        count.held += held;
        count.usable += held + if found.is_tainted { 0 } else { free };
    }
    let counts = counts.into_iter();
    counts.map(|(r, (unit, count))| (r, unit, count)).collect()
}

/// Whether another claim can get a part of a shared device.
fn has_room(shared: &PoolDevice<'_>) -> bool {
    let limits = shared.device.shared_capacity.iter();
    limits.filter(|(_, all)| **all > 0).all(|(name, all)| {
        let used = shared.holders.iter();
        let used = used.filter_map(|h| h.used_capacity.get(name));
        used.fold(0i64, |sum, n| sum.saturating_add(*n)) < *all
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A device of a GPU with 4 parts that takes `parts` of them.
    fn device(name: &str, gpu: &str, parts: i64, tainted: bool) -> Device {
        Device {
            name: name.into(),
            node: "n".into(),
            unit: if parts == 4 {
                GpuUnit::Gpu
            } else {
                GpuUnit::Partition
            },
            profile: (parts < 4).then(|| format!("{parts}g")),
            gpu: Some(gpu.into()),
            model: None,
            memory_mib: Some(parts * 10),
            driver_version: None,
            cuda_version: None,
            uses: Counters::from([((gpu.into(), "parts".into()), parts)]),
            shared_capacity: BTreeMap::new(),
            tainted,
        }
    }

    /// Free and held devices by resource, next to how many accept new Pods.
    fn count(devices: &[Device], held: &[&str], gpus: &[&str]) -> Vec<(String, i64, i64, i64)> {
        let claimed = |used: &[(&str, i64)]| ClaimedDevice {
            driver: "d".into(),
            pool: "p".into(),
            device: String::new(),
            used_capacity: used.iter().map(|(n, v)| (n.to_string(), *v)).collect(),
        };
        let all_of_it = claimed(&[("memory", 30)]);
        let holders: Vec<Vec<&ClaimedDevice>> = devices
            .iter()
            .map(|d| {
                held.iter()
                    .filter(|name| **name == d.name)
                    .map(|_| &all_of_it)
                    .collect()
            })
            .collect();
        let devices = devices
            .iter()
            .zip(&holders)
            .map(|(device, holders)| PoolDevice {
                device,
                resource: device.profile.clone().unwrap_or("whole".into()),
                holders,
                is_tainted: device.tainted,
            });
        let counters = gpus
            .iter()
            .map(|gpu| ((gpu.to_string(), "parts".to_string()), 4));
        let counts = count_pool(devices.collect(), counters.collect()).into_iter();
        counts
            .map(|(r, _, c)| (r, c.all, c.usable, c.held))
            .collect()
    }

    fn split_gpu(gpu: &str) -> Vec<Device> {
        let small = (0..4).map(|i| device(&format!("{gpu}-s{i}"), gpu, 1, false));
        let half = (0..2).map(|i| device(&format!("{gpu}-h{i}"), gpu, 2, false));
        let whole = device(&format!("{gpu}-whole"), gpu, 4, false);
        small.chain(half).chain([whole]).collect()
    }

    #[test]
    fn a_gpu_counts_once_although_it_is_offered_in_many_ways() {
        let row = |name: &str, all, usable, held| (name.to_string(), all, usable, held);
        let both = [split_gpu("a"), split_gpu("b")].concat();
        assert_eq!(count(&both, &[], &["a", "b"]), [row("whole", 2, 2, 0)]);
        // The rest of a split GPU is counted in parts of the size that it already has
        assert_eq!(
            count(&both, &["a-s0"], &["a", "b"]),
            [row("1g", 4, 4, 1), row("whole", 1, 1, 0)]
        );
        assert_eq!(
            count(&both, &["a-h0"], &["a", "b"]),
            [row("2g", 2, 2, 1), row("whole", 1, 1, 0)]
        );
        assert_eq!(
            count(&both, &["a-whole"], &["a", "b"]),
            [row("whole", 2, 2, 1)]
        );
    }

    #[test]
    fn a_tainted_gpu_hides_no_healthy_one() {
        let gpus = [device("a", "a", 4, true), device("b", "b", 4, false)];
        let whole = |usable| [("whole".to_string(), 2, usable, 1)];
        // What is usable and not held is free
        assert_eq!(count(&gpus, &["a"], &["a", "b"]), whole(2));
        assert_eq!(count(&gpus, &["b"], &["a", "b"]), whole(1));
    }

    #[test]
    fn a_shared_gpu_is_free_until_its_memory_is_used_up() {
        let mut gpu = device("a", "a", 4, false);
        gpu.unit = GpuUnit::Share;
        gpu.uses = Counters::new();
        gpu.shared_capacity = BTreeMap::from([("memory".to_string(), 60)]);
        let gpus = [gpu];
        for (holders, all) in [(0, 1), (1, 2), (2, 2)] {
            let held = vec!["a"; holders];
            assert_eq!(
                count(&gpus, &held, &[]),
                [("whole".to_string(), all, all, holders as i64)]
            );
        }
    }
}
