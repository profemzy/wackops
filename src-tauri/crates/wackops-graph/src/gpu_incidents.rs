//! Finds GPU problems that the general incident rules miss or cannot explain.

use crate::container_state_field;
use crate::dra::{is_offered, kinds_that_hide_gpus};
use crate::gpu::{
    PodsRead, belongs_to, build_gpu_overview, has_unknown_devices, is_coming_up, is_failing,
    is_marked, is_ready, label,
};
use crate::gpu_room::describe;
use std::collections::{BTreeMap, HashMap};
use wackops_domain::{
    FindingCategory, FindingEvidence, FindingSeverity, GpuCounts, GpuFacts, GpuNode, GpuOverview,
    GpuPod, GpuSlots, GpuWorkload, HealthStatus, IncidentFinding, LONGEST_PLAUSIBLE_LOAD_SECONDS,
    PodGpuFacts, ResourceRef, ResourceSummary, StartStep, StartStepKind, StartStepState,
};

/// A new node first has to install its GPU driver.
const NODE_SETUP_SECONDS: i64 = 15 * 60;
const SOFTWARE_START_SECONDS: i64 = 10 * 60;
const SERVICE_SETUP_SECONDS: i64 = 2 * 60;
const SHOWN: usize = 5;

/// Adds the GPU problems in front of what the general rules found, and removes the findings that
/// say the same with less detail. `services` are the AI services in scope, and `unread_devices` the
/// kinds of Dynamic Resource Allocation (DRA) objects that matter but could not be read.
pub fn add_gpu_incidents(
    found: Vec<IncidentFinding>,
    nodes: Option<&[ResourceSummary]>,
    pods: PodsRead<'_>,
    services: &[ResourceSummary],
    unread_devices: &[String],
) -> Vec<IncidentFinding> {
    let overview = build_gpu_overview(nodes, pods, services, |_| true);
    let all = pods.items().unwrap_or_default();
    let cluster = Cluster {
        nodes_read: nodes.is_some(),
        is_outdated: matches!(pods, PodsRead::Outdated(_)),
        pods: all
            .iter()
            .map(|p| (p.resource_ref.uid.as_str(), p))
            .collect(),
        nodes: nodes.unwrap_or_default(),
        services,
        unread_devices,
        overview: &overview,
    };
    let mut gpu = Vec::new();
    let mut covered: Vec<Covered> = Vec::new();
    for pod in &overview.waiting {
        if let Some(finding) = cluster.blocked_pod(pod) {
            covered.push(Covered::Scheduling(pod.target.uid.clone()));
            gpu.push(finding);
        }
    }
    for pod in all {
        if let Some((finding, container)) = cluster.failed_model_files(pod) {
            covered.push(Covered::Container(pod.resource_ref.uid.clone(), container));
            gpu.push(finding);
        }
    }
    // Each of these Pods already says which service it belongs to
    let explained: Vec<&str> = gpu.iter().map(|f| f.target.uid.as_str()).collect();
    let services = overview.workloads.iter();
    let services: Vec<_> = services
        .filter_map(|row| cluster.unavailable_service(row, &explained))
        .collect();
    gpu.extend(services);
    for node in &overview.nodes {
        gpu.extend(cluster.degraded_node(node));
    }
    let rest = found
        .into_iter()
        .filter(|finding| !covered.iter().any(|c| c.says_more_than(finding)));
    gpu.into_iter().chain(rest).collect()
}

/// What a GPU finding explains better than the general rules.
enum Covered {
    Scheduling(String),
    Container(String, String),
}

impl Covered {
    fn says_more_than(&self, finding: &IncidentFinding) -> bool {
        if finding.category != FindingCategory::Incident {
            return false;
        }
        match self {
            Self::Scheduling(uid) => {
                finding.target.uid == *uid && finding.id.ends_with(":FailedScheduling")
            }
            Self::Container(uid, container) => {
                let field = container_state_field(container);
                finding.target.uid == *uid && finding.evidence.iter().any(|e| e.field == field)
            }
        }
    }
}

/// Why no node takes a Pod, as far as GPUs are the reason.
struct Cause {
    text: String,
    guidance: String,
    /// There are enough GPUs, but other Pods hold them.
    gpus_are_taken: bool,
}

impl Cause {
    fn new(text: impl Into<String>, guidance: &str) -> Self {
        Self {
            text: text.into(),
            guidance: guidance.into(),
            gpus_are_taken: false,
        }
    }
}

struct Cluster<'a> {
    nodes_read: bool,
    is_outdated: bool,
    nodes: &'a [ResourceSummary],
    pods: HashMap<&'a str, &'a ResourceSummary>,
    services: &'a [ResourceSummary],
    unread_devices: &'a [String],
    overview: &'a GpuOverview,
}

impl Cluster<'_> {
    fn blocked_pod(&self, waiting: &GpuPod) -> Option<IncidentFinding> {
        let pod = *self.pods.get(waiting.target.uid.as_str())?;
        let facts = pod_facts(pod)?;
        let reason = facts.unscheduled_reason.as_ref()?;
        if facts.held_back || pod.relations.terminating {
            return None;
        }
        let mut evidence = vec![evidence(
            "Scheduler",
            "status.conditions[PodScheduled]",
            reason.clone(),
        )];
        evidence.extend(self.holders(&waiting.requests));
        let wanted = describe(&waiting.requests);
        let Cause {
            text: mut cause,
            mut guidance,
            gpus_are_taken,
        } = self.why_blocked(facts);
        let mut severity = FindingSeverity::Critical;
        if let Some(old) = self.older_pod_in_the_way(pod).filter(|_| gpus_are_taken) {
            severity = FindingSeverity::Warning;
            cause += &format!(" The older Pod {old} of the same Deployment holds what it needs.");
            guidance = "A rolling update starts the new Pod before it stops the old one. Set maxSurge to 0, or the strategy to Recreate, so that the old Pod frees its GPU first. With one replica, the service is then down until the new Pod is ready. If another object creates the Deployment, change it there.".into();
        }
        Some(finding(
            format!("gpu-blocked:{}", waiting.target.uid),
            severity,
            format!("No node for GPU Pod {}", waiting.target.name),
            format!("It needs {wanted}. {cause}{}", self.service_of(pod)),
            pod,
            evidence,
            &guidance,
        ))
    }

    fn why_blocked(&self, facts: &PodGpuFacts) -> Cause {
        let read = "Read the message of the scheduler. Taints, node labels, memory and CPU are common reasons.";
        if !self.nodes_read {
            return Cause::new("WackOps could not read which GPUs the nodes have.", read);
        }
        if self.is_outdated {
            return Cause::new(
                "What WackOps knows about the GPUs is from an earlier read, so it is not known if some are free now.",
                "Restore the connection to the cluster, then analyze again.",
            );
        }
        // If the nodes still count as known, other kinds of GPUs are what could not be read
        let is_known = facts.claims.is_empty()
            && !self.nodes.iter().any(has_unknown_devices)
            && facts.requests.keys().all(|r| is_offered(self.nodes, r))
            && self
                .unread_devices
                .iter()
                .any(|kind| kind == "ResourceSlices");
        let kinds = kinds_that_hide_gpus(self.unread_devices).join(", ");
        if !kinds.is_empty() && !is_known {
            return Cause::new(
                format!("WackOps could not read {kinds}, so it is not known if GPUs are free."),
                read,
            );
        }
        if self.nodes.iter().any(has_unknown_devices) {
            return Cause::new(
                "A Dynamic Resource Allocation (DRA) driver is just updating its list of GPUs, so it is not known if some are free.",
                "Analyze again in a minute.",
            );
        }
        // A Pod without a node that has devices shares them, or is about to start
        if let Some(device) = facts.devices.first() {
            return Cause::new(
                format!(
                    "Its ResourceClaim {} already has its GPUs, so it must run on the node that has them.",
                    device.claim
                ),
                "Read the message of the scheduler, and compare the CPU, memory and taints of that node with what the Pod needs.",
            );
        }
        if facts.is_selective {
            return Cause::new(
                "It asks for certain devices through Dynamic Resource Allocation (DRA). WackOps does not check which devices match.",
                "Read the message of the scheduler. Then compare the ResourceClaim of the Pod and its DeviceClass with the devices in the ResourceSlices.",
            );
        }
        for (resource, wanted) in &facts.requests {
            let slots = || {
                let nodes = self.overview.nodes.iter();
                nodes.flat_map(move |node| {
                    let slots = node.slots.iter().filter(move |s| s.resource == *resource);
                    slots.map(move |s| (node, s))
                })
            };
            if slots().all(|(_, s)| s.allocatable == 0) {
                return Cause::new(
                    format!("No node reports a usable {resource}."),
                    "Check the GPU software on the nodes that have GPUs, or add a node with this kind of GPU.",
                );
            }
            let largest = slots().map(|(_, s)| s.allocatable).max().unwrap_or(0);
            if largest < *wanted {
                return Cause::new(
                    format!(
                        "No node has more than {largest} x {resource}, and a Pod cannot use GPUs of two nodes."
                    ),
                    "Request fewer GPUs, or add a node with enough of them.",
                );
            }
            if !self.overview.pods_complete {
                return Cause::new(
                    "Pods in other namespaces were not checked, so it is not known if GPUs are free.",
                    "Read the message of the scheduler. The GPU view shows who holds the GPUs.",
                );
            }
            let free = |s: &GpuSlots| (s.allocatable - s.requested.unwrap_or(0)).max(0);
            let open = slots().filter(|(node, _)| node.accepts_pods);
            let most = open.map(|(_, s)| free(s)).max().unwrap_or(0);
            if most < *wanted {
                let mut cordoned = slots().filter(|(node, s)| {
                    node.status_label == "Ready,SchedulingDisabled" && free(s) >= *wanted
                });
                let guidance = match cordoned.next() {
                    Some((node, _)) => format!(
                        "Node {} has enough free, but it is set to take no new Pods. Uncordon it if its maintenance is over.",
                        node.target.name
                    ),
                    None => "Stop a Pod that holds GPUs, or add a GPU node.".into(),
                };
                return Cause {
                    text: match most {
                        0 => format!("No node that accepts Pods has a free {resource}."),
                        _ => format!(
                            "No node that accepts Pods has more than {most} x {resource} free."
                        ),
                    },
                    guidance,
                    gpus_are_taken: true,
                };
            }
        }
        if !self.unread_devices.is_empty() {
            return Cause::new(
                "Enough GPUs are free on a node, but WackOps could not read if a DeviceTaintRule keeps new Pods away from them.",
                read,
            );
        }
        Cause::new(
            "Enough GPUs are free on a node, so something else keeps it from running there.",
            read,
        )
    }

    /// For each node with the needed GPUs, how many are in use and by which Pods.
    fn holders(&self, requests: &GpuCounts) -> Vec<FindingEvidence> {
        let nodes = self.overview.nodes.iter();
        let used = nodes.flat_map(|node| {
            let slots = node.slots.iter();
            let slots = slots.filter(|s| s.allocatable > 0 && requests.contains_key(&s.resource));
            slots.filter_map(move |s| Some((node, s, s.requested?)))
        });
        let used: Vec<_> = used.collect();
        let more = used.len().saturating_sub(SHOWN);
        let shown = used.into_iter().take(SHOWN);
        let mut found: Vec<_> = shown
            .map(|(node, slot, requested)| {
                let pods = node.pods.iter();
                let pods = pods.filter(|p| p.requests.contains_key(&slot.resource));
                let names: Vec<String> = pods.map(|p| full_name(&p.target)).collect();
                let held = match names.len() {
                    0 => String::new(),
                    n if n > SHOWN => {
                        format!(", by {} and {} more", names[..SHOWN].join(", "), n - SHOWN)
                    }
                    _ => format!(", by {}", names.join(", ")),
                };
                let (name, resource) = (&node.target.name, &slot.resource);
                evidence(
                    &format!("Node {name}"),
                    counted_in(node),
                    format!(
                        "{requested} of {} x {resource} in use{held}",
                        slot.allocatable
                    ),
                )
            })
            .collect();
        if more > 0 {
            found.push(evidence(
                "Nodes",
                "GPUs in use",
                format!("{more} more not shown"),
            ));
        }
        found
    }

    /// An older version of this Pod whose GPUs would be enough for it.
    fn older_pod_in_the_way(&self, pod: &ResourceSummary) -> Option<String> {
        let (deployment, version) = deployment_of(pod)?;
        let wanted = &pod_facts(pod)?.requests;
        let open = self.overview.nodes.iter().filter(|n| n.accepts_pods);
        let mut holders = open.flat_map(|node| node.pods.iter().map(move |held| (node, held)));
        let found = holders.find(|(node, held)| {
            let is_older_version = || {
                let old = self.pods.get(held.target.uid.as_str())?;
                let (name, other) = deployment_of(old)?;
                let same = !old.relations.terminating
                    && old.resource_ref.namespace == pod.resource_ref.namespace
                    && name == deployment
                    && other != version;
                Some(same && old.created_at? < pod.created_at?)
            };
            let is_enough = wanted.iter().all(|(resource, count)| {
                let slots = node.slots.iter().find(|s| s.resource == *resource);
                let free = slots.map_or(0, |s| (s.allocatable - s.requested.unwrap_or(0)).max(0));
                free + held.requests.get(resource).copied().unwrap_or(0) >= *count
            });
            is_enough && is_older_version() == Some(true)
        });
        found.map(|(_, held)| held.target.name.clone())
    }

    fn failed_model_files(&self, pod: &ResourceSummary) -> Option<(IncidentFinding, String)> {
        let facts = pod_facts(pod).filter(|f| !f.finished)?;
        let runs_ai = !facts.requests.is_empty()
            || facts.server.is_some()
            || self.services.iter().any(|s| belongs_to(pod, s));
        if !runs_ai || pod.relations.terminating {
            return None;
        }
        let status = |step: &StartStep| {
            let mut init = pod.containers.iter().filter(|c| c.is_init);
            init.find(|c| c.name == step.container)
        };
        let (step, problem) = facts
            .start
            .iter()
            .filter(|step| step.kind == StartStepKind::ModelFiles)
            .find_map(|step| {
                let blocked = status(step).and_then(|c| c.reason.as_deref()).filter(|r| {
                    matches!(
                        *r,
                        "ImagePullBackOff"
                            | "ErrImagePull"
                            | "InvalidImageName"
                            | "CreateContainerConfigError"
                            | "CreateContainerError"
                    )
                });
                if let Some(reason) = blocked {
                    return Some((step, format!("cannot start ({reason})")));
                }
                // While it runs again, the code says how it ended before
                let code = step.exit_code.filter(|code| *code != 0);
                match (step.state, code) {
                    (StartStepState::Done, _) => None,
                    (StartStepState::Running, Some(code)) => {
                        Some((step, format!("failed with exit code {code} and runs again")))
                    }
                    (_, Some(code)) => Some((step, format!("failed with exit code {code}"))),
                    (StartStepState::Failed, None) => Some((step, "failed".into())),
                    _ => None,
                }
            })?;
        let container = &step.container;
        let status = status(step);
        let ended = status.and_then(|c| c.last_termination.as_ref()?.reason.as_deref());
        let now = status.and_then(|c| c.reason.as_deref());
        let guidance = if [ended, now].contains(&Some("OOMKilled")) {
            "It ran out of memory. Raise the memory limit of this container."
        } else if problem.starts_with("cannot start") {
            "Check the image of this container, and the Secrets and ConfigMaps that it uses."
        } else {
            "Open the logs of this container. Missing access to the storage, a wrong path and a full disk are common reasons."
        };
        let mut facts = vec![format!("restarts={}", status.map_or(0, |c| c.restarts))];
        facts.extend(now.map(|reason| format!("state={reason}")));
        facts.extend(ended.map(|reason| format!("last end={reason}")));
        let found = finding(
            format!("gpu-model-files:{}", pod.resource_ref.uid),
            FindingSeverity::Critical,
            format!("Model files are missing: Pod {}", pod.resource_ref.name),
            format!(
                "Container {container} {problem}, so the model cannot load.{}",
                self.service_of(pod)
            ),
            pod,
            vec![evidence(
                "Pod initContainerStatus",
                &format!("status.initContainerStatuses[{container}]"),
                facts.join(", "),
            )],
            guidance,
        );
        Some((found, container.clone()))
    }

    /// `explained` are the Pods that have a finding of their own.
    fn unavailable_service(
        &self,
        row: &GpuWorkload,
        explained: &[&str],
    ) -> Option<IncidentFinding> {
        if row.health != HealthStatus::Danger {
            return None;
        }
        let uid = &row.target.uid;
        let service = self.services.iter().find(|s| s.resource_ref.uid == *uid)?;
        let (reason, is_undecided) = match &service.gpu {
            Some(GpuFacts::Service {
                not_ready_reason,
                is_undecided,
                ..
            }) => (not_ready_reason.clone(), *is_undecided),
            _ => (None, false),
        };
        let pods = row.pods.as_ref();
        let own = self.pods.values().filter(|p| belongs_to(p, service));
        let own: Vec<_> = own
            .filter_map(|pod| Some((*pod, pod_facts(pod)?)))
            .filter(|(pod, facts)| !facts.finished && !pod.relations.terminating)
            .collect();
        let needs_time = |(pod, facts): &(&ResourceSummary, &PodGpuFacts)| {
            let is_new = pod.node_name.is_none()
                && facts.unscheduled_reason.is_none()
                && pod
                    .age_seconds
                    .is_none_or(|age| age <= LONGEST_PLAUSIBLE_LOAD_SECONDS);
            !is_failing(pod) && (facts.held_back || is_new || is_coming_up(pod, facts))
        };
        let is_fine = |p: &(&ResourceSummary, &PodGpuFacts)| is_ready(p.0) || needs_time(p);
        let is_new = service
            .age_seconds
            .is_some_and(|age| age < SERVICE_SETUP_SECONDS);
        // Some services only report ready once all of their Pods are
        let is_starting = own.iter().any(needs_time) && own.iter().all(is_fine);
        let is_updating = is_undecided && own.iter().any(is_fine);
        if service.relations.terminating
            || (row.load_failure.is_none() && (is_new || is_starting || is_updating))
            || own
                .iter()
                .any(|(p, _)| explained.contains(&p.resource_ref.uid.as_str()))
        {
            return None;
        }
        let kind = &row.target.kind;
        let mut facts = vec![evidence(
            &format!("{kind} status"),
            "status",
            reason.unwrap_or_else(|| row.status_label.clone()),
        )];
        if let Some(failure) = &row.load_failure {
            facts.push(evidence(
                &format!("{kind} status"),
                "status.modelStatus",
                failure.clone(),
            ));
        }
        if let Some(pods) = pods {
            facts.push(evidence(
                "Pods",
                "Ready",
                format!("{} of {} ready", pods.ready, pods.total),
            ));
        }
        let serves = pods.is_some_and(|p| p.ready > 0);
        let (summary, guidance) = match (&row.load_failure, pods) {
            (Some(failure), _) => (
                format!("Its model could not be loaded: {failure}."),
                "Open the logs of its Pod. A wrong model path or format and too little GPU memory are common reasons.",
            ),
            (None, Some(pods)) if pods.total == 0 => (
                "WackOps found no active Pods of it.".into(),
                "Look at its conditions and events to see why no Pods were created.",
            ),
            (None, Some(_)) if serves => (
                "Some of its Pods are ready, but the service is not.".into(),
                "Look at its conditions. The route to the service or one of its parts may not be ready.",
            ),
            (None, Some(_)) => (
                "None of its Pods is ready.".into(),
                "Open the logs and events of its Pods.",
            ),
            (None, None) => (
                format!("It reports: {}.", row.status_label),
                "Look at its conditions and Pods.",
            ),
        };
        let severity = if serves {
            FindingSeverity::Warning
        } else {
            FindingSeverity::Critical
        };
        Some(finding(
            format!("gpu-service:{uid}"),
            severity,
            format!("{kind} {} is not ready", row.target.name),
            summary,
            service,
            facts,
            guidance,
        ))
    }

    fn degraded_node(&self, node: &GpuNode) -> Vec<IncidentFinding> {
        let uid = &node.target.uid;
        let Some(object) = self.nodes.iter().find(|n| n.resource_ref.uid == *uid) else {
            return Vec::new();
        };
        let Some(GpuFacts::Node {
            capacity,
            allocatable,
            ..
        }) = &object.gpu
        else {
            return Vec::new();
        };
        // A node that is not ready has a finding of its own
        if node.health == HealthStatus::Danger || object.relations.terminating {
            return Vec::new();
        }
        let name = &node.target.name;
        let broken: Vec<_> = node
            .platform
            .iter()
            .filter(|p| p.role != "Metrics exporter" && p.role != "Feature discovery")
            .filter_map(|p| Some((p, *self.pods.get(p.target.uid.as_str())?)))
            .filter(|(p, pod)| {
                let had_time = pod
                    .age_seconds
                    .is_none_or(|age| age >= SOFTWARE_START_SECONDS);
                !pod.relations.terminating
                    && p.health != HealthStatus::Healthy
                    && (is_failing(pod) || had_time)
            })
            .collect();
        let software = broken.iter().map(|(p, _)| {
            let state = match p.status_label.as_str() {
                "Running" => "Not ready",
                other => other,
            };
            evidence(
                &format!("{} {}", p.role, full_name(&p.target)),
                "status",
                state.to_string(),
            )
        });
        let software: Vec<_> = software.collect();

        let count = |counts: &GpuCounts| counts.values().sum::<i64>();
        let has_plugin = node.platform.iter().any(|p| p.role == "Device plugin");
        // Kubernetes keeps the name of a resource with the number 0 after its plugin is gone.
        // Without that and a plugin, GPUs may be handed out in another way.
        let should_offer = has_plugin || (is_marked(object) && !capacity.is_empty());
        let is_new = object
            .age_seconds
            .is_some_and(|age| age < NODE_SETUP_SECONDS);
        if count(allocatable) == 0 {
            if !should_offer || is_new || has_unknown_devices(object) {
                return Vec::new();
            }
            let mut facts = vec![evidence(
                "Node status",
                counted_in(node),
                match count(capacity) {
                    0 => "The node reports no GPUs.".into(),
                    all => format!("0 of {all} usable"),
                },
            )];
            let knows_pods = self.overview.pods_complete;
            if knows_pods && !has_plugin {
                facts.push(evidence(
                    "Pods",
                    "Device plugin",
                    "None found on this node.".into(),
                ));
            }
            facts.extend(software);
            return vec![finding(
                format!("gpu-node:{uid}"),
                FindingSeverity::Critical,
                format!("Node {name} offers no GPUs"),
                "New Pods cannot get a GPU here. Pods that already run keep theirs.".into(),
                object,
                facts,
                match offers_devices(node) {
                    true => {
                        "All its GPUs have a taint that keeps new Pods away. Read the taints in its ResourceSlices, and the DeviceTaintRules of the cluster."
                    }
                    false => {
                        "Check the device plugin and the GPU driver on this node. If this cluster should use Dynamic Resource Allocation (DRA), check its DRA driver."
                    }
                },
            )];
        }

        let mut found = Vec::new();
        let unusable: Vec<String> = capacity
            .iter()
            .filter_map(|(resource, all)| {
                let usable = allocatable.get(resource).copied().unwrap_or(0);
                (usable < *all).then(|| format!("{usable} of {all} x {resource} usable"))
            })
            .collect();
        if !unusable.is_empty() {
            found.push(finding(
                format!("gpu-node:{uid}"),
                FindingSeverity::Critical,
                format!("Node {name} has GPUs that cannot be used"),
                format!("Only {}.", unusable.join(", ")),
                object,
                vec![evidence(
                    "Node status",
                    match offers_devices(node) {
                        true => counted_in(node),
                        false => "status.allocatable / status.capacity",
                    },
                    unusable.join(", "),
                )],
                match offers_devices(node) {
                    true => "These GPUs have a taint that keeps new Pods away. The DRA driver sets one on unhealthy GPUs. Read the taints in the ResourceSlices of the node, and the DeviceTaintRules of the cluster.",
                    false => "The device plugin takes unhealthy GPUs out of use. Open its logs, and look for driver errors (XID) in the system log of the node. While GPU partitions are changed, this can be normal for some minutes.",
                },
            ));
        }
        let mut tainted: BTreeMap<&str, Vec<String>> = BTreeMap::new();
        for pod in &node.pods {
            for device in pod.devices.iter().filter(|d| d.is_tainted) {
                let holders = tainted.entry(&device.name).or_default();
                holders.push(full_name(&pod.target));
            }
        }
        if !tainted.is_empty() {
            let each = tainted.iter();
            let each = each.map(|(name, pods)| format!("{name} ({})", pods.join(", ")));
            found.push(finding(
                format!("gpu-taint:{uid}"),
                FindingSeverity::Warning,
                format!("Node {name} has GPUs in use that have a taint"),
                "The Pods on them keep running, but may not get them back after a restart.".into(),
                object,
                vec![evidence(
                    "ResourceSlices",
                    "taints",
                    each.collect::<Vec<_>>().join(", "),
                )],
                "The DRA driver taints unhealthy GPUs. Read the taints in the ResourceSlices of the node, and the DeviceTaintRules of the cluster. Look for driver errors (XID) in the system log of the node.",
            ));
        }
        for ((part, pod), state) in broken.iter().zip(software) {
            found.push(finding(
                format!("gpu-software:{}", part.target.uid),
                FindingSeverity::Warning,
                format!("{} on Node {name} is not healthy", part.role),
                "GPUs are still offered, but new Pods may not get one or may fail to start.".into(),
                pod,
                vec![state],
                "Open the logs and events of this Pod.",
            ));
        }
        found
    }

    fn service_of(&self, pod: &ResourceSummary) -> String {
        let service = self.services.iter().find(|s| belongs_to(pod, s));
        service.map_or_else(String::new, |s| {
            let target = &s.resource_ref;
            format!(" It belongs to {} {}.", target.kind, target.name)
        })
    }
}

fn offers_devices(node: &GpuNode) -> bool {
    node.slots.iter().any(|s| s.is_device)
}

/// Where Kubernetes keeps the number of GPUs of a node.
fn counted_in(node: &GpuNode) -> &'static str {
    match offers_devices(node) {
        true => "ResourceSlices",
        false => "status.allocatable",
    }
}

fn pod_facts(pod: &ResourceSummary) -> Option<&PodGpuFacts> {
    match &pod.gpu {
        Some(GpuFacts::Pod(facts)) => Some(facts),
        _ => None,
    }
}

/// The name of the Deployment that a Pod comes from, and the version of its template.
pub(crate) fn deployment_of(pod: &ResourceSummary) -> Option<(&str, &str)> {
    let version = label(pod, "pod-template-hash")?;
    let set = pod.owner_refs.iter().find(|o| o.kind == "ReplicaSet")?;
    let name = set.name.strip_suffix(version)?.strip_suffix('-')?;
    Some((name, version))
}

fn full_name(target: &ResourceRef) -> String {
    match &target.namespace {
        Some(namespace) => format!("{namespace}/{}", target.name),
        None => target.name.clone(),
    }
}

fn evidence(source: &str, field: &str, message: String) -> FindingEvidence {
    FindingEvidence {
        source: source.into(),
        field: field.into(),
        message,
        observed_at: None,
    }
}

fn finding(
    id: String,
    severity: FindingSeverity,
    title: String,
    summary: String,
    object: &ResourceSummary,
    evidence: Vec<FindingEvidence>,
    guidance: &str,
) -> IncidentFinding {
    IncidentFinding {
        id,
        category: FindingCategory::Incident,
        severity,
        title,
        summary,
        target: object.resource_ref.clone(),
        evidence,
        guidance: guidance.into(),
        is_heuristic_advice: false,
        first_seen: None,
        last_seen: None,
        occurrence_count: 1,
    }
}
