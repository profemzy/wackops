//! Works out who holds the GPUs, who waits for them and which AI services run on them.

use std::collections::BTreeMap;
use wackops_domain::{
    AI_SERVICE_KINDS, GpuCounts, GpuFacts, GpuNode, GpuOverview, GpuPlatformPod, GpuPod,
    GpuSharing, GpuSlots, GpuTotals, GpuWorkload, HealthStatus, LONGEST_PLAUSIBLE_LOAD_SECONDS,
    PodGpuFacts, ResourceSummary, StartStep, StartStepState, WorkloadPods,
};

#[derive(Debug, Clone, Copy)]
pub enum PodsRead<'a> {
    AllNamespaces(&'a [ResourceSummary]),
    /// Only some namespaces could be read, so other Pods may hold GPUs too.
    Partial(&'a [ResourceSummary]),
    Unread,
}

impl<'a> PodsRead<'a> {
    fn items(self) -> Option<&'a [ResourceSummary]> {
        match self {
            Self::AllNamespaces(pods) | Self::Partial(pods) => Some(pods),
            Self::Unread => None,
        }
    }

    fn all(self) -> Option<&'a [ResourceSummary]> {
        match self {
            Self::AllNamespaces(pods) => Some(pods),
            Self::Partial(_) | Self::Unread => None,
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

/// Names of the DaemonSets that make GPUs usable, and what each one does.
const PLATFORM_ROLES: [(&str, &str); 10] = [
    ("nvidia-device-plugin", "Device plugin"),
    ("nvidia-gpu-device-plugin", "Device plugin"),
    ("amdgpu-device-plugin", "Device plugin"),
    ("amd-gpu-device-plugin", "Device plugin"),
    ("intel-gpu-plugin", "Device plugin"),
    ("nvidia-driver", "Driver"),
    ("nvidia-container-toolkit", "Container toolkit"),
    ("nvidia-dcgm-exporter", "Metrics exporter"),
    ("gpu-feature-discovery", "Feature discovery"),
    ("nvidia-operator-validator", "Validator"),
];

fn is_gpu_node(node: &ResourceSummary) -> bool {
    let Some(GpuFacts::Node { capacity, .. }) = &node.gpu else {
        return false;
    };
    let label = |key: &str| node.labels.get(key).map(String::as_str);
    capacity.values().any(|count| *count > 0)
        || label("nvidia.com/gpu.present") == Some("true")
        || MODEL_LABELS.iter().any(|key| label(key).is_some())
}

/// Facts of a Pod that still holds its GPUs or waits for them.
fn active_pod(pod: &ResourceSummary) -> Option<&PodGpuFacts> {
    match &pod.gpu {
        Some(GpuFacts::Pod(facts)) if !facts.finished => Some(facts),
        _ => None,
    }
}

fn gpu_total(counts: &GpuCounts) -> i64 {
    counts.values().sum()
}

fn is_ready(pod: &ResourceSummary) -> bool {
    pod.status_label == "Running" && pod.health == HealthStatus::Healthy
}

fn node_slots(node: &ResourceSummary, pods: PodsRead<'_>) -> Vec<GpuSlots> {
    let Some(GpuFacts::Node {
        capacity,
        allocatable,
    }) = &node.gpu
    else {
        return Vec::new();
    };
    let requested = pods.all().map(|pods| {
        let mut requested = GpuCounts::new();
        for pod in pods {
            if pod.node_name.as_deref() == Some(node.resource_ref.name.as_str())
                && let Some(facts) = active_pod(pod)
            {
                for (resource, count) in &facts.requests {
                    *requested.entry(resource.clone()).or_default() += count;
                }
            }
        }
        requested
    });
    capacity
        .iter()
        .filter(|(_, count)| **count > 0)
        .map(|(resource, count)| GpuSlots {
            resource: resource.clone(),
            capacity: *count,
            allocatable: allocatable.get(resource).copied().unwrap_or(0),
            requested: requested
                .as_ref()
                .map(|r| r.get(resource).copied().unwrap_or(0)),
        })
        .collect()
}

pub fn gpu_totals(nodes: &[ResourceSummary], pods: PodsRead<'_>) -> GpuTotals {
    let nodes: Vec<_> = nodes
        .iter()
        .filter(|n| is_gpu_node(n))
        .map(|n| (n, node_slots(n, pods)))
        .collect();
    let slots = || nodes.iter().flat_map(|(_, slots)| slots);
    GpuTotals {
        allocatable: slots().map(|s| s.allocatable).sum(),
        requested: pods
            .all()
            .map(|_| slots().filter_map(|s| s.requested).sum()),
        largest_free: pods.all().map(|_| {
            nodes
                .iter()
                .filter(|(node, _)| accepts_pods(node))
                .flat_map(|(_, slots)| slots)
                .map(|s| s.allocatable - s.requested.unwrap_or(0))
                .fold(0, i64::max)
        }),
    }
}

fn accepts_pods(node: &ResourceSummary) -> bool {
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
            (!facts.requests.is_empty()).then(|| GpuPod {
                target: pod.resource_ref.clone(),
                service: services
                    .iter()
                    .find(|service| belongs_to(pod, service))
                    .map(|service| service.resource_ref.name.clone()),
                gpus: gpu_total(&facts.requests),
                ready: is_ready(pod),
                health: pod.health,
                status_label: pod.status_label.clone(),
                unscheduled_reason: facts.unscheduled_reason.clone(),
            })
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
        let relevant = !facts.requests.is_empty() || facts.server.is_some();
        (relevant && !services.iter().any(|s| belongs_to(pod, s))).then(|| pod_row(pod, facts))
    }));
    workloads.sort_by(|a, b| {
        let gpus = |w: &GpuWorkload| w.pods.as_ref().map_or(0, |p| p.gpus);
        gpus(b)
            .cmp(&gpus(a))
            .then_with(|| a.target.namespace.cmp(&b.target.namespace))
            .then_with(|| a.target.name.cmp(&b.target.name))
    });

    GpuOverview {
        totals: nodes.map(|nodes| gpu_totals(nodes, pods)),
        nodes: nodes
            .unwrap_or_default()
            .iter()
            .filter(|n| is_gpu_node(n))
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
        unread: Vec::new(),
    }
}

fn describe_node(node: &ResourceSummary, pods: PodsRead<'_>, held: Vec<GpuPod>) -> GpuNode {
    let label = |key: &str| node.labels.get(key).cloned();
    let number = |key: &str| label(key)?.parse::<i64>().ok();
    let slots = node_slots(node, pods);
    let product = MODEL_LABELS.iter().find_map(|key| label(key));
    GpuNode {
        target: node.resource_ref.clone(),
        health: node.health,
        status_label: node.status_label.clone(),
        sharing: sharing(node, &slots, product.as_deref()),
        model: product.map(|p| p.trim_end_matches("-SHARED").replace(['-', '_'], " ")),
        family: label("nvidia.com/gpu.family").or_else(|| label("amd.com/gpu.family")),
        memory_mib: number("nvidia.com/gpu.memory").or_else(|| {
            let gib = label("amd.com/gpu.vram")?;
            Some(gib.trim_end_matches('G').parse::<i64>().ok()? * 1024)
        }),
        driver_version: label("nvidia.com/cuda.driver-version.full"),
        cuda_version: label("nvidia.com/cuda.runtime-version.full"),
        gpu_count: number("nvidia.com/gpu.count"),
        slots,
        pods: held,
        platform: platform_pods(node, pods.items().unwrap_or_default()),
    }
}

fn sharing(
    node: &ResourceSummary,
    slots: &[GpuSlots],
    product: Option<&str>,
) -> Option<GpuSharing> {
    let label = |key: &str| node.labels.get(key).map(String::as_str);
    if slots.iter().any(|s| s.resource.contains("/mig-"))
        || product.is_some_and(|p| p.contains("-MIG-"))
    {
        return Some(GpuSharing::Mig);
    }
    match label("nvidia.com/gpu.sharing-strategy") {
        Some("mps") => Some(GpuSharing::Mps),
        Some("time-slicing") => Some(GpuSharing::TimeSlicing),
        Some("none") => Some(GpuSharing::Exclusive),
        // Older versions of the label tool report only the number of shares
        _ => match label("nvidia.com/gpu.replicas")?.parse::<i64>().ok()? {
            shares if shares > 1 => Some(GpuSharing::TimeSlicing),
            _ => Some(GpuSharing::Exclusive),
        },
    }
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
                health: pod.health,
                status_label: pod.status_label.clone(),
            })
        })
        .collect();
    found.sort_by(|a, b| a.role.cmp(&b.role));
    found
}

fn belongs_to(pod: &ResourceSummary, service: &ResourceSummary) -> bool {
    let target = &service.resource_ref;
    let group = target.api_version.split('/').next().unwrap_or_default();
    pod.resource_ref.namespace == target.namespace
        && AI_SERVICE_KINDS.iter().any(|known| {
            known.kind == target.kind
                && known.group == group
                && pod.labels.get(known.name_label) == Some(&target.name)
                && known
                    .marker
                    .is_none_or(|(key, value)| pod.labels.get(key).is_some_and(|v| v == value))
        })
}

fn service_row(service: &ResourceSummary, pods: Option<&[ResourceSummary]>) -> GpuWorkload {
    let own: Option<Vec<_>> = pods.map(|pods| {
        pods.iter()
            .filter(|pod| belongs_to(pod, service))
            .filter_map(|pod| Some((pod, active_pod(pod)?)))
            .collect()
    });
    let load_failure = match &service.gpu {
        Some(GpuFacts::Service { load_failure }) => load_failure.clone(),
        _ => None,
    };
    let starting = service.health == HealthStatus::Danger
        && load_failure.is_none()
        && own.iter().flatten().any(|(_, facts)| is_starting(facts));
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
        pods: own.map(|own| summarize_pods(&own)),
    }
}

/// The Pod works on its first start and has not failed so far.
fn is_starting(facts: &PodGpuFacts) -> bool {
    facts.start.iter().all(|s| {
        s.state != StartStepState::Failed
            && (s.state != StartStepState::Running || s.exit_code.is_none())
    }) && facts.start.iter().any(|s| {
        s.state == StartStepState::Running
            && s.seconds
                .is_some_and(|seconds| seconds <= LONGEST_PLAUSIBLE_LOAD_SECONDS)
    })
}

fn pod_row(pod: &ResourceSummary, facts: &PodGpuFacts) -> GpuWorkload {
    GpuWorkload {
        target: pod.resource_ref.clone(),
        health: pod.health,
        status_label: pod.status_label.clone(),
        server: facts.server.clone(),
        load_failure: None,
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
        gpus: pods.iter().map(|(_, f)| gpu_total(&f.requests)).sum(),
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

/// How far a start is from done. A failed step matters most.
fn trouble(start: &[StartStep]) -> (bool, usize) {
    let is = |state| move |step: &&StartStep| step.state == state;
    (
        start.iter().any(|s| is(StartStepState::Failed)(&s)),
        start
            .iter()
            .filter(|s| !is(StartStepState::Done)(s))
            .count(),
    )
}
