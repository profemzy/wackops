//! Counts the GPUs that Dynamic Resource Allocation (DRA) hands out, and adds them to the Nodes and
//! Pods in the same form as the ones of a device plugin.

use crate::gpu::active_pod;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use wackops_domain::{
    ClaimedDevice, Counters, Device, DeviceAsk, DeviceClaim, DeviceClass, DeviceSlice, DeviceTaint,
    GpuFacts, GpuUnit, HeldDevice, NodeDevices, ResourceSummary,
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

/// Adds GPUs from DRA. `objects` are the ResourceSlices, ResourceClaims, DeviceClasses and
/// DeviceTaintRules of the cluster.
pub fn add_devices(
    nodes: &mut [ResourceSummary],
    pods: &mut [ResourceSummary],
    objects: &[ResourceSummary],
    claims_read: bool,
) {
    let inventory = Inventory::new(objects);
    for node in nodes {
        let name = &node.resource_ref.name;
        let Some((counts, mut devices)) = inventory.describe_node(name) else {
            continue;
        };
        devices.held = devices.held.filter(|_| claims_read);
        if let Some(GpuFacts::Node {
            capacity,
            allocatable,
            devices: found,
        }) = &mut node.gpu
        {
            for (resource, count) in counts {
                *capacity.entry(resource.clone()).or_default() += count.all;
                *allocatable.entry(resource).or_default() += count.usable;
            }
            *found = Some(devices);
        }
    }
    for pod in pods {
        inventory.add_to_pod(pod);
    }
}

/// How many of one resource a node has.
#[derive(Default)]
struct Count {
    all: i64,
    /// Without the ones that a taint keeps from new Pods.
    usable: i64,
    held: i64,
}

type DeviceId<'a> = (&'a str, &'a str, &'a str);

struct Inventory<'a> {
    slices: Vec<&'a DeviceSlice>,
    /// By namespace and name.
    claims: HashMap<(&'a str, &'a str), &'a DeviceClaim>,
    classes: HashMap<&'a str, &'a DeviceClass>,
    taints: Vec<&'a DeviceTaint>,
    /// How often claims hold each device, and what they use of a shared one.
    held: HashMap<DeviceId<'a>, Vec<&'a ClaimedDevice>>,
}

fn id_of(claimed: &ClaimedDevice) -> DeviceId<'_> {
    (&claimed.driver, &claimed.pool, &claimed.device)
}

impl<'a> Inventory<'a> {
    fn new(objects: &'a [ResourceSummary]) -> Self {
        let mut slices: Vec<&DeviceSlice> = Vec::new();
        let mut claims = HashMap::new();
        let mut classes = HashMap::new();
        let mut taints = Vec::new();
        for object in objects {
            let target = &object.resource_ref;
            match &object.gpu {
                Some(GpuFacts::DeviceSlice(slice)) => slices.push(slice),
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
        // While a driver updates a pool, slices of the old generation can still exist
        let mut newest: HashMap<(&str, &str), i64> = HashMap::new();
        for slice in &slices {
            let generation = newest.entry((&slice.driver, &slice.pool)).or_default();
            *generation = slice.generation.max(*generation);
        }
        slices.retain(|s| newest[&(s.driver.as_str(), s.pool.as_str())] == s.generation);

        let mut held: HashMap<DeviceId<'_>, Vec<&ClaimedDevice>> = HashMap::new();
        for device in claims
            .values()
            .flat_map(|claim: &&DeviceClaim| &claim.devices)
        {
            held.entry(id_of(device)).or_default().push(device);
        }
        Self {
            slices,
            claims,
            classes,
            taints,
            held,
        }
    }

    /// The name that Pods can use to ask for a whole GPU of the driver, or the driver itself.
    fn whole(&self, driver: &str) -> String {
        let of_driver = self.classes.values().filter(|c| c.driver == driver);
        let mut names = of_driver.filter_map(|c| c.extended_resource.as_deref());
        let name = names.find(|name| name.ends_with("/gpu"));
        name.unwrap_or(driver).to_string()
    }

    fn resource(&self, driver: &str, device: &Device) -> String {
        match (device.unit, &device.profile) {
            (GpuUnit::Gpu, _) => self.whole(driver),
            (GpuUnit::Share, _) => format!("{driver}/gpu.shared"),
            (GpuUnit::Partition, Some(size)) => format!("{driver}/mig-{size}"),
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

    fn describe_node(&self, node: &str) -> Option<(BTreeMap<String, Count>, NodeDevices)> {
        let all: Vec<(&DeviceSlice, &Device)> = self
            .slices
            .iter()
            .flat_map(|slice| slice.devices.iter().map(move |device| (*slice, device)))
            .filter(|(_, device)| device.node == node)
            .collect();
        if all.is_empty() {
            return None;
        }
        let mut counts: BTreeMap<String, Count> = BTreeMap::new();
        let mut units = BTreeMap::new();
        let pools: BTreeSet<_> = all.iter().map(|(s, _)| (&s.driver, &s.pool)).collect();
        for (driver, pool) in pools {
            let of_pool = all
                .iter()
                .filter(|(s, _)| (&s.driver, &s.pool) == (driver, pool));
            let devices = of_pool.map(|(slice, device)| PoolDevice {
                device,
                resource: self.resource(driver, device),
                holders: self
                    .held
                    .get(&(driver.as_str(), pool.as_str(), device.name.as_str()))
                    .map_or(&[], Vec::as_slice),
                is_tainted: self.is_tainted(slice, device),
            });
            let of_pool = self
                .slices
                .iter()
                .filter(|s| (&s.driver, &s.pool) == (driver, pool));
            let counters = of_pool.flat_map(|s| s.counters.clone()).collect();
            count_pool(devices.collect(), counters, &mut counts, &mut units);
        }
        counts.retain(|_, count| count.all > 0);
        let gpus: Option<BTreeSet<_>> = all
            .iter()
            .map(|(s, d)| Some((&s.driver, &s.pool, d.gpu.as_ref()?)))
            .collect();
        let whole = || all.iter().filter(|(_, d)| d.unit != GpuUnit::Partition);
        let first =
            |of: fn(&Device) -> &Option<String>| all.iter().find_map(|(_, d)| of(d).clone());
        let models: BTreeSet<&str> = all.iter().filter_map(|(_, d)| d.model.as_deref()).collect();
        let models: Vec<&str> = models.into_iter().collect();
        let devices = NodeDevices {
            held: Some(
                counts
                    .iter()
                    .map(|(name, count)| (name.clone(), count.held))
                    .collect(),
            ),
            units,
            gpu_count: gpus.map(|gpus| gpus.len() as i64),
            model: (!models.is_empty()).then(|| models.join(" + ")),
            memory_mib: whole().find_map(|(_, d)| d.memory_mib),
            driver_version: first(|d| &d.driver_version),
            cuda_version: first(|d| &d.cuda_version),
        };
        Some((counts, devices))
    }

    fn add_to_pod(&self, pod: &mut ResourceSummary) {
        let namespace = pod.resource_ref.namespace.clone().unwrap_or_default();
        let uid = pod.resource_ref.uid.clone();
        let has_node = pod.node_name.is_some();
        let Some(GpuFacts::Pod(facts)) = &mut pod.gpu else {
            return;
        };
        for used in &facts.claims {
            let Some(claim) = self.claims.get(&(namespace.as_str(), used.name.as_str())) else {
                continue;
            };
            let other_pods = claim.pods.iter().filter(|p| **p != uid).count();
            if !claim.devices.is_empty() {
                for resource in &used.stands_for {
                    facts.requests.remove(resource);
                }
            }
            for claimed in &claim.devices {
                let resource = match self.find(claimed) {
                    Some(device) => self.resource(&claimed.driver, device),
                    // The driver stopped, or the GPU is gone
                    None => self.whole(&claimed.driver),
                };
                *facts.requests.entry(resource.clone()).or_default() += 1;
                facts.devices.push(HeldDevice {
                    name: claimed.device.clone(),
                    resource,
                    claim: used.name.clone(),
                    other_pods,
                });
            }
            // Kubernetes makes the other claims only after it found a node
            if claim.devices.is_empty() && !has_node {
                for ask in &claim.asks {
                    let Some(class) = self.classes.get(ask.class.as_str()) else {
                        continue;
                    };
                    let (resource, is_selective) = self.asked_for(ask, class);
                    *facts.requests.entry(resource).or_default() += ask.count;
                    facts.is_selective |= is_selective;
                }
            }
        }
    }

    /// The resource that the request stands for, and whether conditions limit it that WackOps does
    /// not check. Drivers name the class of their whole GPUs after themselves.
    fn asked_for(&self, ask: &DeviceAsk, class: &DeviceClass) -> (String, bool) {
        match ask.class == class.driver && !ask.is_selective {
            true => (self.whole(&class.driver), false),
            false => (ask.class.clone(), true),
        }
    }

    fn find(&self, claimed: &ClaimedDevice) -> Option<&'a Device> {
        let mut pool = self
            .slices
            .iter()
            .filter(|s| (&s.driver, &s.pool) == (&claimed.driver, &claimed.pool));
        pool.find_map(|s| s.devices.iter().find(|d| d.name == claimed.device))
    }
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
    counts: &mut BTreeMap<String, Count>,
    units: &mut BTreeMap<String, GpuUnit>,
) {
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
        (
            d.holders.is_empty(),
            d.is_tainted,
            d.device.unit == GpuUnit::Partition,
            !sizes_in_use.contains(&size),
            -d.device.memory_mib.unwrap_or(0),
            d.device.name.clone(),
        )
    });
    for found in devices {
        let (free, held) = match found.device.unit {
            GpuUnit::Share => (i64::from(has_room(&found)), found.holders.len() as i64),
            _ if !found.holders.is_empty() => (0, 1),
            _ => {
                let fits = |(counter, amount): (&(String, String), &i64)| {
                    left.get(counter).is_some_and(|left| left >= amount)
                };
                if !found.device.uses.iter().all(fits) {
                    continue;
                }
                for (counter, amount) in &found.device.uses {
                    *left.entry(counter.clone()).or_default() -= amount;
                }
                (1, 0)
            }
        };
        let count = counts.entry(found.resource.clone()).or_default();
        count.all += free + held;
        count.held += held;
        if !found.is_tainted {
            count.usable += free + held;
        }
        units.insert(found.resource, found.device.unit);
    }
}

/// Whether another claim can get a part of a shared device.
fn has_room(shared: &PoolDevice<'_>) -> bool {
    shared.device.shared_capacity.iter().all(|(name, all)| {
        let used = shared.holders.iter();
        let used: i64 = used.filter_map(|h| h.used_capacity.get(name)).sum();
        used < *all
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
        let mut counts = BTreeMap::new();
        count_pool(
            devices.collect(),
            counters.collect(),
            &mut counts,
            &mut BTreeMap::new(),
        );
        let rows = counts.into_iter();
        rows.map(|(name, c)| (name, c.all, c.usable, c.held))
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
    fn a_tainted_gpu_stays_held_but_is_not_offered() {
        let gpus = [device("a", "a", 4, true), device("b", "b", 4, false)];
        assert_eq!(
            count(&gpus, &["a"], &["a", "b"]),
            [("whole".to_string(), 2, 1, 1)]
        );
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
