//! Works out who holds the GPUs, who waits for them and which AI services run on them.

use crate::gpu_incidents::deployment_of;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use wackops_domain::{
    AI_SERVICE_KINDS, AiServiceCount, AiServiceKind, ContextId, FindingCategory, FindingEvidence,
    FindingSeverity, GpuCounts, GpuFacts, GpuLive, GpuNode, GpuNodeReadings, GpuOverview,
    GpuPlatformPod, GpuPod, GpuPodDetails, GpuQueue, GpuSharing, GpuSlots, GpuSummary, GpuTotals,
    GpuUnit, GpuWorkload, HealthStatus, IncidentFinding, LONGEST_PLAUSIBLE_LOAD_SECONDS,
    NodeDevices, PodGpuFacts, QueuedWorkload, ResourceRef, ResourceSummary, StartStep,
    StartStepState, WaitingGpuPods, WorkloadPods, WorkloadScaler,
};

#[derive(Debug, Clone, Copy)]
pub enum PodsRead<'a> {
    AllNamespaces(&'a [ResourceSummary]),
    /// Only some namespaces could be read, so other Pods may hold GPUs too.
    Partial(&'a [ResourceSummary]),
    /// From an earlier read, so GPUs may be free or taken by now.
    Outdated(&'a [ResourceSummary]),
    Unread,
}

impl<'a> PodsRead<'a> {
    pub(crate) fn items(self) -> Option<&'a [ResourceSummary]> {
        match self {
            Self::AllNamespaces(pods) | Self::Partial(pods) | Self::Outdated(pods) => Some(pods),
            Self::Unread => None,
        }
    }

    fn all(self) -> Option<&'a [ResourceSummary]> {
        match self {
            Self::AllNamespaces(pods) => Some(pods),
            Self::Partial(_) | Self::Outdated(_) | Self::Unread => None,
        }
    }
}

/// Labels that name the GPU model, set by the NVIDIA, AMD and Intel tools and by GKE.
const MODEL_LABELS: [&str; 4] = [
    "nvidia.com/gpu.product",
    "amd.com/gpu.product-name",
    "gpu.intel.com/product",
    "cloud.google.com/gke-accelerator",
];

/// Names of the DaemonSets that make GPUs usable, and what each one does. The first match counts:
/// the chart of the NVIDIA device plugin puts its own name in front of the other names.
const PLATFORM_ROLES: [(&str, &str); 16] = [
    ("gpu-feature-discovery", "Feature discovery"),
    ("mps-control-daemon", "MPS"),
    ("nvidia-device-plugin", "Device plugin"),
    ("nvidia-gpu-device-plugin", "Device plugin"),
    ("amdgpu-device-plugin", "Device plugin"),
    ("amd-gpu-device-plugin", "Device plugin"),
    ("intel-gpu-plugin", "Device plugin"),
    ("nvidia-dra-driver", "DRA driver"),
    ("dra-driver-nvidia-gpu", "DRA driver"),
    ("gpu-dra-driver", "DRA driver"),
    ("intel-gpu-resource-driver", "DRA driver"),
    ("dra-example-driver", "DRA driver"),
    ("nvidia-driver", "Driver"),
    ("nvidia-container-toolkit", "Container toolkit"),
    ("nvidia-dcgm-exporter", "Metrics exporter"),
    ("nvidia-operator-validator", "Validator"),
];

/// A new node first has to install its GPU driver.
pub(crate) const NODE_SETUP_SECONDS: i64 = 15 * 60;

fn is_gpu_node(node: &ResourceSummary, pods: PodsRead<'_>) -> bool {
    let Some(GpuFacts::Node {
        capacity, devices, ..
    }) = &node.gpu
    else {
        return false;
    };
    let label = |key: &str| node.labels.get(key).map(String::as_str);
    // The count drops to 0 when the device plugin stops, but running Pods keep their GPUs
    !capacity.is_empty()
        || devices.as_ref().is_some_and(|d| d.gpu_count.is_some())
        || label("nvidia.com/gpu.present") == Some("true")
        || MODEL_LABELS.iter().any(|key| label(key).is_some())
        || active_pods_on(node, pods.items().unwrap_or_default())
            .any(|(_, facts)| !facts.requests.is_empty())
}

fn active_pods_on<'a>(
    node: &ResourceSummary,
    pods: &'a [ResourceSummary],
) -> impl Iterator<Item = (&'a ResourceSummary, &'a PodGpuFacts)> {
    pods.iter()
        .filter(|pod| pod.node_name.as_deref() == Some(node.resource_ref.name.as_str()))
        .filter_map(|pod| Some((pod, active_pod(pod)?)))
}

/// What Pods ask for or hold together.
#[derive(Default)]
pub(crate) struct Held {
    pub by_requests: GpuCounts,
    /// Pods that use the same claim hold the same GPUs, which count once.
    pub by_claims: GpuCounts,
}

impl Held {
    pub fn by<'a>(pods: impl Iterator<Item = (&'a ResourceSummary, &'a PodGpuFacts)>) -> Self {
        let mut held = Self::default();
        let mut seen = HashSet::new();
        for (pod, facts) in pods {
            for (resource, count) in &facts.requests {
                let counts = facts.claimed.values();
                let claimed: i64 = counts.filter_map(|c| c.get(resource)).sum();
                *held.by_requests.entry(resource.clone()).or_default() += count - claimed;
            }
            for (claim, counts) in &facts.claimed {
                if seen.insert((&pod.resource_ref.namespace, claim)) {
                    for (resource, count) in counts {
                        *held.by_claims.entry(resource.clone()).or_default() += count;
                    }
                }
            }
        }
        held
    }

    pub fn total(&self) -> i64 {
        gpu_total(&self.by_requests) + gpu_total(&self.by_claims)
    }
}

/// Facts of a Pod that still holds its GPUs or waits for them.
pub(crate) fn active_pod(pod: &ResourceSummary) -> Option<&PodGpuFacts> {
    match &pod.gpu {
        Some(GpuFacts::Pod(facts)) if !facts.finished => Some(facts),
        _ => None,
    }
}

fn gpu_total(counts: &GpuCounts) -> i64 {
    counts.values().sum()
}

/// The containers of a Pod on a dead node still look healthy.
fn shown_health(pod: &ResourceSummary) -> HealthStatus {
    match pod.health {
        HealthStatus::Healthy if !is_ready(pod) => HealthStatus::Warning,
        health => health,
    }
}

pub(crate) fn is_ready(pod: &ResourceSummary) -> bool {
    pod.status_label == "Running"
        && pod.health == HealthStatus::Healthy
        && active_pod(pod).is_some_and(|facts| facts.ready)
}

fn node_slots(node: &ResourceSummary, pods: PodsRead<'_>) -> Vec<GpuSlots> {
    let Some(GpuFacts::Node {
        capacity,
        allocatable,
        devices,
    }) = &node.gpu
    else {
        return Vec::new();
    };
    let held = Held::by(active_pods_on(node, pods.items().unwrap_or_default()));
    let count = |counts: &GpuCounts, resource: &str| counts.get(resource).copied().unwrap_or(0);
    let held_by_pods = |resource: &str| {
        let counts = [&held.by_requests, &held.by_claims];
        counts.iter().map(|c| count(c, resource)).sum::<i64>()
    };
    // What a Pod has from an old plugin can be one of the devices, by another name
    let is_old = |devices: &NodeDevices, resource: &String| {
        !devices.has_plugin
            && !devices.units.contains_key(resource)
            && count(capacity, resource) == 0
    };
    let hides_old = |devices: &NodeDevices| {
        let mut held = held.by_requests.iter().filter(|(_, count)| **count > 0);
        held.any(|(resource, _)| is_old(devices, resource))
    };
    let requested = |resource: &str| {
        let Some(devices) = devices else {
            return pods.all().map(|_| held_by_pods(resource));
        };
        if devices.is_unknown {
            let from_plugin = count(capacity, resource) > 0;
            return pods
                .all()
                .filter(|_| from_plugin)
                .map(|_| held_by_pods(resource));
        }
        let by_claims = count(devices.held.as_ref()?, resource);
        // Claims also show the GPUs of Pods that could not be read
        match devices.units.contains_key(resource) && !devices.has_plugin {
            // Nobody knows what Pods elsewhere still have from the plugin
            true if devices.replaced_plugin && pods.all().is_none() => None,
            true if hides_old(devices) => None,
            true => Some(by_claims + count(&held.by_requests, resource)),
            false => pods.all().map(|_| {
                count(&held.by_requests, resource) + by_claims.max(count(&held.by_claims, resource))
            }),
        }
    };
    let held_names = held.by_requests.iter().chain(&held.by_claims);
    let held_names = held_names.filter(|(_, count)| **count > 0).map(|(r, _)| r);
    let resources: BTreeSet<&String> = capacity.keys().chain(held_names).collect();
    resources
        .into_iter()
        .map(|resource| {
            let device = devices.as_ref().and_then(|d| d.units.get(resource));
            GpuSlots {
                resource: resource.clone(),
                unit: device.copied().unwrap_or_else(|| unit(node, resource)),
                capacity: count(capacity, resource),
                allocatable: count(allocatable, resource),
                requested: requested(resource),
                is_device: device.is_some(),
            }
        })
        // Pods keep what they hold after the device plugin is gone
        .filter(|s| s.capacity > 0 || held_by_pods(&s.resource) > 0)
        .collect()
}

pub(crate) fn has_unknown_devices(node: &ResourceSummary) -> bool {
    matches!(&node.gpu, Some(GpuFacts::Node { devices: Some(d), .. }) if d.is_unknown)
}

pub(crate) fn label<'a>(node: &'a ResourceSummary, key: &str) -> Option<&'a str> {
    node.labels.get(key).map(String::as_str)
}

/// Whether labels say that the node has GPUs.
pub(crate) fn is_marked(node: &ResourceSummary) -> bool {
    label(node, "nvidia.com/gpu.present") == Some("true") || model_label(node).is_some()
}

pub(crate) fn model_label(node: &ResourceSummary) -> Option<&str> {
    MODEL_LABELS.iter().find_map(|key| label(node, key))
}

/// Every GPU of the node is split the same way, and each part is offered as if it were a GPU.
fn offers_partitions_as_gpus(node: &ResourceSummary) -> bool {
    model_label(node).is_some_and(|model| model.contains("-MIG-"))
        || label(node, "cloud.google.com/gke-gpu-partition-size").is_some()
}

fn unit(node: &ResourceSummary, resource: &str) -> GpuUnit {
    let named_partition = resource.contains("/mig-")
        || (resource.contains("_nps") && !resource.starts_with("amd.com/spx"));
    if named_partition || offers_partitions_as_gpus(node) {
        return GpuUnit::Partition;
    }
    match label_sharing(node) {
        Some(GpuSharing::TimeSlicing | GpuSharing::Mps) => GpuUnit::Share,
        // The NVIDIA device plugin can rename a shared GPU
        _ if resource.ends_with(".shared") => GpuUnit::Share,
        _ => GpuUnit::Gpu,
    }
}

fn gpu_totals(nodes: &[ResourceSummary], pods: PodsRead<'_>) -> GpuTotals {
    let nodes: Vec<_> = nodes
        .iter()
        .filter(|n| is_gpu_node(n, pods))
        .map(|n| (n, node_slots(n, pods)))
        .collect();
    let slots = || nodes.iter().flat_map(|(_, slots)| slots);
    let free = |whole: bool| {
        nodes
            .iter()
            .filter(|(node, _)| accepts_pods(node))
            .flat_map(|(_, slots)| slots)
            .filter(move |s| (s.unit == GpuUnit::Gpu) == whole)
            .map(|s| (s.allocatable - s.requested.unwrap_or(0)).max(0))
    };
    let requested: Option<i64> = pods.all().and_then(|_| slots().map(|s| s.requested).sum());
    GpuTotals {
        allocatable: slots().map(|s| s.allocatable).sum(),
        requested,
        largest_free: requested.map(|_| free(true).max().unwrap_or(0)),
        free_shares: requested.map(|_| free(false).sum()),
    }
}

pub(crate) fn accepts_pods(node: &ResourceSummary) -> bool {
    node.status_label.starts_with("Ready") && !node.status_label.contains("SchedulingDisabled")
}

/// `services` are the AI services in scope. `in_scope` limits the workloads, but never the nodes.
pub fn build_gpu_overview(
    nodes: Option<&[ResourceSummary]>,
    pods: PodsRead<'_>,
    services: &[ResourceSummary],
    in_scope: impl Fn(&ResourceSummary) -> bool,
) -> GpuOverview {
    let all_pods = pods.items().unwrap_or_default();
    let gpu_pods: Vec<GpuPod> = all_pods
        .iter()
        .filter_map(|pod| {
            let facts = active_pod(pod)?;
            let service = || services.iter().find(|service| belongs_to(pod, service));
            (!facts.requests.is_empty())
                .then(|| gpu_pod(pod, facts, service().map(|s| s.resource_ref.name.clone())))
        })
        .collect();
    let on_node: BTreeMap<&str, &str> = all_pods
        .iter()
        .filter_map(|p| Some((p.resource_ref.uid.as_str(), p.node_name.as_deref()?)))
        .collect();
    let node_of = |pod: &GpuPod| on_node.get(pod.target.uid.as_str()).copied();

    let mut workloads: Vec<GpuWorkload> = services
        .iter()
        .map(|service| service_row(service, pods.items()))
        .collect();
    workloads.extend(all_pods.iter().filter(|p| in_scope(p)).filter_map(|pod| {
        let facts = active_pod(pod)?;
        (is_gpu_or_ai_pod(facts) && !services.iter().any(|s| belongs_to(pod, s)))
            .then(|| pod_row(pod, facts))
    }));
    workloads.sort_by(|a, b| {
        let gpus = |w: &GpuWorkload| w.pods.as_ref().map_or(0, |p| p.gpus);
        gpus(b)
            .cmp(&gpus(a))
            .then_with(|| a.target.namespace.cmp(&b.target.namespace))
            .then_with(|| a.target.name.cmp(&b.target.name))
    });

    GpuOverview {
        // A node with unknown GPUs makes every sum wrong
        totals: nodes
            .filter(|nodes| !nodes.iter().any(has_unknown_devices))
            .map(|nodes| gpu_totals(nodes, pods)),
        nodes: nodes
            .unwrap_or_default()
            .iter()
            .filter(|n| is_gpu_node(n, pods))
            .map(|node| {
                let name = node.resource_ref.name.as_str();
                let held = gpu_pods.iter().filter(|p| node_of(p) == Some(name));
                describe_node(node, pods, held.cloned().collect())
            })
            .collect(),
        waiting: gpu_pods
            .iter()
            .filter(|p| node_of(p).is_none())
            .cloned()
            .collect(),
        workloads,
        queues: Vec::new(),
        queued: Vec::new(),
        pods_complete: pods.all().is_some(),
        services_complete: true,
        unread: Vec::new(),
    }
}

/// Names the KEDA object of each workload, and adds the workloads that it scaled to 0. `workloads`
/// are the Deployments and StatefulSets in scope.
pub fn add_scaling(
    overview: &mut GpuOverview,
    pods: PodsRead<'_>,
    services: &[ResourceSummary],
    scalers: &[ResourceSummary],
    workloads: &[ResourceSummary],
) {
    let pods = pods.items().unwrap_or_default();
    let scaler_of = |object: &ResourceSummary, kind: &str, name: &str| {
        scalers.iter().find(|scaler| {
            let target = scaler.relations.scale_target.as_ref();
            scaler.resource_ref.namespace == object.resource_ref.namespace
                && target.is_some_and(|(k, n)| k == kind && n == name)
        })
    };
    let of_itself = |o: &ResourceSummary| scaler_of(o, &o.resource_ref.kind, &o.resource_ref.name);
    let of_pod = |pod: &ResourceSummary| {
        let (kind, name) = scaled_owner_of(pod)?;
        scaler_of(pod, kind, name)
    };
    for row in &mut overview.workloads {
        let is_row = |o: &&ResourceSummary| o.resource_ref.uid == row.target.uid;
        let found = match services.iter().find(is_row) {
            Some(service) => {
                let own_pods = pods.iter().filter(|p| belongs_to(p, service));
                let own_workloads = workloads.iter().filter(|w| belongs_to(w, service));
                let of_pods = own_pods.filter_map(of_pod).next();
                of_itself(service)
                    .or(of_pods)
                    .or_else(|| own_workloads.filter_map(of_itself).next())
            }
            None => pods.iter().find(is_row).and_then(of_pod),
        };
        row.scaler = found.and_then(workload_scaler);
    }
    // Its last Pods can still run, and then they are listed
    let listed: BTreeSet<&str> = overview
        .workloads
        .iter()
        .map(|w| w.target.uid.as_str())
        .collect();
    let listed_pods = pods
        .iter()
        .filter(|p| listed.contains(p.resource_ref.uid.as_str()));
    let listed_owners: BTreeSet<_> = listed_pods
        .filter_map(|p| Some((&p.resource_ref.namespace, scaled_owner_of(p)?)))
        .collect();
    let at_zero = workloads.iter().filter(|w| {
        let w_ref = &w.resource_ref;
        w.replicas_desired == Some(0)
            && !services.iter().any(|service| belongs_to(w, service))
            && !listed_owners
                .contains(&(&w_ref.namespace, (w_ref.kind.as_str(), w_ref.name.as_str())))
    });
    let at_zero = at_zero.filter_map(|workload| {
        let Some(GpuFacts::Template {
            requests, server, ..
        }) = &workload.gpu
        else {
            return None;
        };
        let scaler = workload_scaler(of_itself(workload)?)?;
        (!requests.is_empty() || server.is_some()).then(|| GpuWorkload {
            target: workload.resource_ref.clone(),
            health: HealthStatus::Info,
            status_label: "Scaled to 0".into(),
            server: server.clone(),
            load_failure: None,
            gitops_owner: workload.gitops_owner(),
            scaler: Some(scaler),
            pods: Some(summarize_pods(&[])),
        })
    });
    let at_zero: Vec<_> = at_zero.collect();
    overview.workloads.extend(at_zero);
}

/// Kind and name of the Deployment or StatefulSet that a Pod belongs to.
fn scaled_owner_of(pod: &ResourceSummary) -> Option<(&str, &str)> {
    if let Some((name, _)) = deployment_of(pod) {
        return Some(("Deployment", name));
    }
    let set = pod.owner_refs.iter().find(|o| o.kind == "StatefulSet")?;
    Some(("StatefulSet", set.name.as_str()))
}

/// Adds the Kueue queues with GPUs, and what waits in them. `objects` are ClusterQueues, LocalQueues
/// and Workloads.
pub fn add_queues(overview: &mut GpuOverview, objects: &[ResourceSummary]) {
    let cluster_queue_of = |namespace: &Option<String>, local_queue: &str| {
        objects.iter().find_map(|object| match &object.gpu {
            Some(GpuFacts::LocalQueue(cluster_queue))
                if object.resource_ref.name == local_queue
                    && object.resource_ref.namespace == *namespace =>
            {
                Some(cluster_queue.clone())
            }
            _ => None,
        })
    };
    for object in objects {
        match &object.gpu {
            Some(GpuFacts::Queue(facts)) if !facts.quotas.is_empty() => {
                overview.queues.push(GpuQueue {
                    target: object.resource_ref.clone(),
                    health: object.health,
                    status_label: object.status_label.clone(),
                    facts: facts.clone(),
                });
            }
            Some(GpuFacts::Queued(facts)) if !facts.requests.is_empty() => {
                let queue = facts.queue.as_deref();
                let cluster_queue =
                    queue.and_then(|queue| cluster_queue_of(&object.resource_ref.namespace, queue));
                let owners = &object.owner_refs;
                let is_own = |pod: &&mut GpuPod| owners.iter().any(|o| o.uid == pod.target.uid);
                let mut own_pods = overview.waiting.iter_mut().filter(is_own).peekable();
                if own_pods.peek().is_none() {
                    overview.queued.push(QueuedWorkload {
                        target: object.resource_ref.clone(),
                        owner: owners.first().map(|o| format!("{} {}", o.kind, o.name)),
                        requests: facts.requests.clone(),
                        queue: facts.queue.clone(),
                        cluster_queue,
                        reason: facts.reason.clone(),
                    });
                    continue;
                }
                // Kubernetes only says that something holds these Pods back
                let place = match (cluster_queue, queue) {
                    (Some(cluster_queue), Some(queue)) => {
                        format!("queue {cluster_queue} (through the local queue {queue})")
                    }
                    (_, Some(queue)) => format!("the local queue {queue}"),
                    _ => "a queue without a name".to_string(),
                };
                for pod in own_pods {
                    let reason = facts
                        .reason
                        .as_deref()
                        .unwrap_or("Kueue gives no reason yet.");
                    pod.unscheduled_reason = Some(format!("Waits in {place}. {reason}"));
                }
            }
            _ => {}
        }
    }
}

fn workload_scaler(scaler: &ResourceSummary) -> Option<WorkloadScaler> {
    let Some(GpuFacts::Scaler(facts)) = &scaler.gpu else {
        return None;
    };
    Some(WorkloadScaler {
        target: scaler.resource_ref.clone(),
        facts: facts.clone(),
    })
}

fn gpu_pod(pod: &ResourceSummary, facts: &PodGpuFacts, service: Option<String>) -> GpuPod {
    GpuPod {
        target: pod.resource_ref.clone(),
        service,
        gpus: gpu_total(&facts.requests),
        requests: facts.requests.clone(),
        claims: facts
            .claimed
            .iter()
            .map(|(claim, counts)| (claim.clone(), gpu_total(counts)))
            .collect(),
        devices: facts.devices.clone(),
        ready: is_ready(pod),
        health: shown_health(pod),
        status_label: pod.status_label.clone(),
        unscheduled_reason: facts.unscheduled_reason.clone(),
    }
}

fn is_gpu_or_ai_pod(facts: &PodGpuFacts) -> bool {
    !facts.requests.is_empty() || facts.server.is_some()
}

/// Whether a Node has GPUs, or a Pod uses them, runs an AI server or has a claim that can be for a GPU.
pub fn uses_gpu(object: &ResourceSummary) -> bool {
    is_gpu_node(object, PodsRead::Unread)
        || active_pod(object)
            .is_some_and(|facts| is_gpu_or_ai_pod(facts) || !facts.claims.is_empty())
}

/// One node as in the overview. `pods` are the ones on this node.
pub fn describe_gpu_node(node: &ResourceSummary, pods: PodsRead<'_>) -> Option<GpuNode> {
    let held = pods.items().unwrap_or_default().iter().filter_map(|pod| {
        let facts = active_pod(pod).filter(|facts| !facts.requests.is_empty())?;
        Some(gpu_pod(pod, facts, labeled_service(pod)))
    });
    is_gpu_node(node, pods).then(|| describe_node(node, pods, held.collect()))
}

pub fn describe_gpu_pod(pod: &ResourceSummary) -> Option<GpuPodDetails> {
    let facts = active_pod(pod).filter(|facts| is_gpu_or_ai_pod(facts))?;
    Some(GpuPodDetails {
        pod: gpu_pod(pod, facts, labeled_service(pod)),
        server: facts.server.clone(),
        runtime_class: facts.runtime_class.clone(),
        start: facts.start.clone(),
    })
}

/// The same numbers as in the overview. `None` if there is no sign of GPUs or AI services.
pub fn gpu_summary(
    nodes: Option<&[ResourceSummary]>,
    pods: PodsRead<'_>,
    services: &[ResourceSummary],
    services_complete: bool,
) -> Option<GpuSummary> {
    let overview = build_gpu_overview(nodes, pods, services, |_| false);
    // Without access to the nodes, only the Pods show that there are GPUs
    let mut active = pods
        .items()
        .unwrap_or_default()
        .iter()
        .filter_map(active_pod);
    let only_pods_show_gpus = nodes.is_none() && active.any(|facts| !facts.requests.is_empty());
    let may_have_more = nodes.is_some_and(|nodes| nodes.iter().any(has_unknown_devices));
    let has_gpus = !overview.nodes.is_empty()
        || !overview.waiting.is_empty()
        || only_pods_show_gpus
        || may_have_more;
    if !has_gpus && services.is_empty() {
        return None;
    }
    let mut units = Vec::new();
    for slot in overview.nodes.iter().flat_map(|n| &n.slots) {
        if !units.contains(&slot.unit) {
            units.push(slot.unit);
        }
    }
    let waiting = pods.items().unwrap_or_default().iter();
    let waiting = waiting
        .filter(|pod| pod.node_name.is_none())
        .filter_map(|pod| Some((pod, active_pod(pod)?)));
    let ready = overview.workloads.iter();
    let ready = ready.filter(|w| w.health == HealthStatus::Healthy).count();
    Some(GpuSummary {
        totals: overview.totals,
        gpu_nodes: overview.nodes.len(),
        units,
        waiting: pods.items().map(|_| WaitingGpuPods {
            pods: overview.waiting.len(),
            gpus: Held::by(waiting).total(),
        }),
        services: services_complete.then_some(AiServiceCount {
            total: overview.workloads.len(),
            ready,
        }),
    })
}

fn describe_node(node: &ResourceSummary, pods: PodsRead<'_>, held: Vec<GpuPod>) -> GpuNode {
    let text = |key: &str| label(node, key).map(String::from);
    let number = |key: &str| label(node, key)?.parse::<i64>().ok();
    let slots = node_slots(node, pods);
    let devices = match &node.gpu {
        Some(GpuFacts::Node { devices, .. }) => devices.as_ref(),
        _ => None,
    };
    // GKE reports only how many Pods share one GPU
    let gke_gpu_count = || {
        let per_gpu =
            number("cloud.google.com/gke-max-shared-clients-per-gpu").filter(|n| *n > 0)?;
        Some(slots.iter().map(|s| s.capacity).sum::<i64>() / per_gpu).filter(|n| *n > 0)
    };
    // For partitions offered as GPUs, the label counts the partitions
    let gpu_count = if offers_partitions_as_gpus(node) {
        None
    } else {
        devices
            .and_then(|d| d.gpu_count)
            .or_else(|| number("nvidia.com/gpu.count"))
            .or_else(gke_gpu_count)
    };
    GpuNode {
        target: node.resource_ref.clone(),
        health: node.health,
        status_label: node.status_label.clone(),
        accepts_pods: accepts_pods(node),
        sharing: sharing(node, &slots),
        devices_unknown: devices.is_some_and(|d| d.is_unknown),
        model: model_label(node)
            .map(|p| p.trim_end_matches("-SHARED").replace(['-', '_'], " "))
            .or_else(|| devices?.model.clone()),
        family: text("nvidia.com/gpu.family").or_else(|| text("amd.com/gpu.family")),
        memory_mib: number("nvidia.com/gpu.memory")
            .or_else(|| {
                let gib = label(node, "amd.com/gpu.vram")?;
                Some(gib.trim_end_matches('G').parse::<i64>().ok()? * 1024)
            })
            .or_else(|| devices?.memory_mib),
        driver_version: text("nvidia.com/cuda.driver-version.full")
            .or_else(|| devices?.driver_version.clone()),
        cuda_version: text("nvidia.com/cuda.runtime-version.full")
            .or_else(|| devices?.cuda_version.clone()),
        gpu_count,
        slots,
        pods: held,
        platform: platform_pods(node, pods.items().unwrap_or_default()),
    }
}

fn sharing(node: &ResourceSummary, slots: &[GpuSlots]) -> Option<GpuSharing> {
    if slots
        .iter()
        .any(|s| s.unit == GpuUnit::Partition && s.resource.contains("nvidia.com/"))
    {
        return Some(GpuSharing::Mig);
    }
    label_sharing(node)
}

fn label_sharing(node: &ResourceSummary) -> Option<GpuSharing> {
    match label(node, "nvidia.com/gpu.sharing-strategy")
        .or_else(|| label(node, "cloud.google.com/gke-gpu-sharing-strategy"))
    {
        Some("mps") => Some(GpuSharing::Mps),
        Some("time-slicing" | "time-sharing") => Some(GpuSharing::TimeSlicing),
        Some("none") => Some(GpuSharing::Exclusive),
        // Older versions of the label tool report only the number of shares
        _ => match label(node, "nvidia.com/gpu.replicas")?
            .parse::<i64>()
            .ok()?
        {
            shares if shares > 1 => Some(GpuSharing::TimeSlicing),
            _ => Some(GpuSharing::Exclusive),
        },
    }
}

/// Whether a device plugin runs on the node, even if it fails.
pub(crate) fn runs_plugin(node: &ResourceSummary, pods: &[ResourceSummary]) -> bool {
    let parts = platform_pods(node, pods);
    parts.iter().any(|p| p.role == "Device plugin")
}

fn platform_pods(node: &ResourceSummary, pods: &[ResourceSummary]) -> Vec<GpuPlatformPod> {
    let mut found: Vec<GpuPlatformPod> = pods
        .iter()
        .filter(|p| p.node_name.as_deref() == Some(node.resource_ref.name.as_str()))
        .filter_map(|pod| {
            let owner = pod.owner_refs.iter().find(|o| o.kind == "DaemonSet")?;
            let (_, role) = PLATFORM_ROLES
                .iter()
                .find(|(name, _)| owner.name.contains(name))?;
            Some(GpuPlatformPod {
                role: role.to_string(),
                target: pod.resource_ref.clone(),
                health: shown_health(pod),
                status_label: pod.status_label.clone(),
            })
        })
        .collect();
    found.sort_by(|a, b| a.role.cmp(&b.role));
    found
}

pub(crate) fn belongs_to(pod: &ResourceSummary, service: &ResourceSummary) -> bool {
    let target = &service.resource_ref;
    let group = target.api_version.split('/').next().unwrap_or_default();
    pod.resource_ref.namespace == target.namespace
        && AI_SERVICE_KINDS.iter().any(|known| {
            known.kind == target.kind
                && known.group == group
                && service_label(pod, known) == Some(&target.name)
        })
}

fn service_label<'a>(pod: &'a ResourceSummary, known: &AiServiceKind) -> Option<&'a String> {
    let is_marked = known
        .marker
        .is_none_or(|(key, value)| pod.labels.get(key).is_some_and(|v| v == value));
    pod.labels.get(known.name_label).filter(|_| is_marked)
}

/// The AI service that the labels of a Pod name, without reading the service.
fn labeled_service(pod: &ResourceSummary) -> Option<String> {
    let mut known = AI_SERVICE_KINDS.iter();
    known.find_map(|known| service_label(pod, known)).cloned()
}

fn service_row(service: &ResourceSummary, pods: Option<&[ResourceSummary]>) -> GpuWorkload {
    let own: Option<Vec<_>> = pods.map(|pods| {
        pods.iter()
            .filter(|pod| belongs_to(pod, service))
            .filter_map(|pod| Some((pod, active_pod(pod)?)))
            .collect()
    });
    let load_failure = match &service.gpu {
        Some(GpuFacts::Service { load_failure, .. }) => load_failure.clone(),
        _ => None,
    };
    let starting = service.health == HealthStatus::Danger
        && load_failure.is_none()
        && own
            .iter()
            .flatten()
            .all(|(pod, _)| !is_failing(pod) && !is_ready(pod))
        && own
            .iter()
            .flatten()
            .any(|(pod, facts)| is_coming_up(pod, facts));
    let (health, status_label) = if starting {
        (HealthStatus::Warning, "Starting".to_string())
    } else {
        (service.health, service.status_label.clone())
    };
    GpuWorkload {
        target: service.resource_ref.clone(),
        health,
        status_label,
        server: own
            .iter()
            .flatten()
            .find_map(|(_, facts)| facts.server.clone()),
        load_failure,
        gitops_owner: service.gitops_owner(),
        scaler: None,
        pods: own.map(|own| summarize_pods(&own)),
    }
}

/// A container failed, or runs again after it ended and is not ready yet, or the Pod was ready before.
pub(crate) fn is_failing(pod: &ResourceSummary) -> bool {
    pod.health == HealthStatus::Danger
        || pod
            .containers
            .iter()
            .any(|c| !c.ready && c.last_termination.is_some())
        || active_pod(pod).is_some_and(|facts| facts.start.iter().any(went_wrong))
}

fn went_wrong(step: &StartStep) -> bool {
    matches!(
        step.state,
        StartStepState::Failed | StartStepState::LostReady
    )
}

/// It has a node and nothing failed, but it is not ready yet. Large images and models take minutes.
pub(crate) fn is_coming_up(pod: &ResourceSummary, facts: &PodGpuFacts) -> bool {
    let is_young = pod
        .age_seconds
        .is_some_and(|age| age <= LONGEST_PLAUSIBLE_LOAD_SECONDS);
    !is_failing(pod)
        && !is_ready(pod)
        && (is_starting(facts) || (pod.node_name.is_some() && is_young))
}

fn is_starting(facts: &PodGpuFacts) -> bool {
    facts.start.iter().any(|s| {
        s.state == StartStepState::Running
            && s.seconds
                .is_some_and(|seconds| seconds <= LONGEST_PLAUSIBLE_LOAD_SECONDS)
    })
}

fn pod_row(pod: &ResourceSummary, facts: &PodGpuFacts) -> GpuWorkload {
    GpuWorkload {
        target: pod.resource_ref.clone(),
        health: shown_health(pod),
        status_label: pod.status_label.clone(),
        server: facts.server.clone(),
        load_failure: None,
        gitops_owner: pod.gitops_owner(),
        scaler: None,
        pods: Some(summarize_pods(&[(pod, facts)])),
    }
}

fn summarize_pods(pods: &[(&ResourceSummary, &PodGpuFacts)]) -> WorkloadPods {
    let mut nodes: Vec<String> = pods
        .iter()
        .filter_map(|(p, _)| p.node_name.clone())
        .collect();
    nodes.sort();
    nodes.dedup();
    WorkloadPods {
        total: pods.len(),
        ready: pods.iter().filter(|(p, _)| is_ready(p)).count(),
        gpus: Held::by(pods.iter().copied()).total(),
        nodes,
        runtime_class: pods.iter().find_map(|(_, f)| f.runtime_class.clone()),
        start: pods
            .iter()
            .map(|(_, f)| &f.start)
            .max_by_key(|start| trouble(start))
            .cloned()
            .unwrap_or_default(),
    }
}

/// How far a start is from done. A step that went wrong matters most.
fn trouble(start: &[StartStep]) -> (bool, usize) {
    let open = start.iter().filter(|s| s.state != StartStepState::Done);
    (start.iter().any(went_wrong), open.count())
}

/// The last error code is no incident, because the driver keeps it after the problem is over, and
/// many codes come from a bug in the program that used the GPU.
pub fn gpu_repair_findings(context_id: &ContextId, live: &GpuLive) -> Vec<IncidentFinding> {
    let broken = live.nodes.iter().flat_map(|node| {
        let gpus = node.gpus.iter().filter(|gpu| gpu.repair_failed);
        gpus.map(move |gpu| (node, gpu))
    });
    broken
        .map(|(GpuNodeReadings { node, exporter, .. }, gpu)| {
            let summary = format!(
                "{} could not replace a broken part of its memory with a spare one.",
                gpu.name
            );
            IncidentFinding {
                id: format!("gpu-repair:{node}:{}", gpu.id),
                category: FindingCategory::Incident,
                severity: FindingSeverity::Critical,
                title: format!("GPU memory repair failed: Node {node}"),
                summary: summary.clone(),
                target: ResourceRef {
                    context_id: context_id.clone(),
                    api_version: "v1".into(),
                    kind: "Node".into(),
                    plural: "nodes".into(),
                    namespace: None,
                    name: node.clone(),
                    uid: String::new(),
                    resource_version: None,
                },
                evidence: vec![FindingEvidence {
                    source: format!("NVIDIA DCGM exporter {exporter}"),
                    field: "Row remapping failure".into(),
                    message: summary,
                    observed_at: None,
                }],
                guidance: "Move the work to another GPU, then run NVIDIA's field diagnostic. It decides whether the GPU has to be replaced.".into(),
                is_heuristic_advice: false,
                first_seen: None,
                last_seen: None,
                occurrence_count: 1,
            }
        })
        .collect()
}
