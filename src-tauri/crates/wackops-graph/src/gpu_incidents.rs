//! Finds GPU problems that the general incident rules miss or cannot explain.

use crate::container_state_field;
use crate::gpu::{PodsRead, belongs_to, build_gpu_overview, is_failing, label, model_label};
use std::collections::HashMap;
use wackops_domain::{
    FindingCategory, FindingEvidence, FindingSeverity, GpuCounts, GpuFacts, GpuNode, GpuOverview,
    GpuPod, GpuWorkload, HealthStatus, IncidentFinding, PodGpuFacts, ResourceRef, ResourceSummary,
    StartStep, StartStepKind, StartStepState,
};

/// A new node first has to install its GPU driver.
const NODE_SETUP_SECONDS: i64 = 15 * 60;
const SOFTWARE_START_SECONDS: i64 = 10 * 60;
const SERVICE_SETUP_SECONDS: i64 = 2 * 60;
const SHOWN: usize = 5;

/// Adds the GPU problems in front of what the general rules found, and removes the findings that
/// say the same with less detail. `services` are the AI services in scope.
pub fn add_gpu_incidents(
    found: Vec<IncidentFinding>,
    nodes: Option<&[ResourceSummary]>,
    pods: PodsRead<'_>,
    services: &[ResourceSummary],
) -> Vec<IncidentFinding> {
    let overview = build_gpu_overview(nodes, pods, services, |_| true);
    let all = pods.items().unwrap_or_default();
    let cluster = Cluster {
        nodes_read: nodes.is_some(),
        pods: all
            .iter()
            .map(|p| (p.resource_ref.uid.as_str(), p))
            .collect(),
        nodes: nodes.unwrap_or_default(),
        services,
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

struct Cluster<'a> {
    nodes_read: bool,
    nodes: &'a [ResourceSummary],
    pods: HashMap<&'a str, &'a ResourceSummary>,
    services: &'a [ResourceSummary],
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
        let (cause, guidance) = self.why_blocked(&waiting.requests);
        let old = self.older_pod_with_gpu(pod);
        let (severity, cause, guidance) = match old {
            Some(old) => (
                FindingSeverity::Warning,
                format!("{cause} The older Pod {old} of the same Deployment holds GPUs itself."),
                "A rolling update starts the new Pod before it stops the old one. Set maxSurge to 0, or the strategy to Recreate, so that the old Pod frees its GPU first. If another object creates the Deployment, change it there.",
            ),
            None => (FindingSeverity::Critical, cause, guidance),
        };
        Some(finding(
            format!("gpu-blocked:{}", waiting.target.uid),
            severity,
            format!("No node for GPU Pod {}", waiting.target.name),
            format!("It needs {wanted}. {cause}{}", self.service_of(pod)),
            pod,
            evidence,
            guidance,
        ))
    }

    /// Why no node takes the Pod, as far as GPUs are the reason.
    fn why_blocked(&self, requests: &GpuCounts) -> (String, &'static str) {
        let add = "Stop a Pod that holds GPUs, or add a GPU node.";
        let read = "Read the message of the scheduler. Taints, node labels, memory and CPU are common reasons.";
        if !self.nodes_read {
            return (
                "WackOps could not read which GPUs the nodes have.".into(),
                read,
            );
        }
        for (resource, wanted) in requests {
            let slots = || {
                let nodes = self.overview.nodes.iter();
                nodes.flat_map(move |node| {
                    let slots = node.slots.iter().filter(move |s| s.resource == *resource);
                    slots.map(move |s| (node, s))
                })
            };
            if slots().all(|(_, s)| s.allocatable == 0) {
                return (
                    format!("No node offers {resource} at the moment."),
                    "Check the GPU software on the nodes that have GPUs, or add a node with this kind of GPU.",
                );
            }
            let largest = slots().map(|(_, s)| s.allocatable).max().unwrap_or(0);
            if largest < *wanted {
                return (
                    format!(
                        "No node has more than {largest} x {resource}, and a Pod cannot use GPUs of two nodes."
                    ),
                    "Request fewer GPUs, or add a node with enough of them.",
                );
            }
            if !self.overview.pods_complete {
                return (
                    "Pods in other namespaces were not checked, so it is not known if GPUs are free.".into(),
                    "Read the message of the scheduler. The GPU view shows who holds the GPUs.",
                );
            }
            let open = slots().filter(|(node, _)| node.accepts_pods);
            let free = open.map(|(_, s)| s.allocatable - s.requested.unwrap_or(0));
            let free = free.max().unwrap_or(0).max(0);
            if free < *wanted {
                return (
                    match free {
                        0 => format!("No node that accepts Pods has a free {resource}."),
                        free => format!(
                            "No node that accepts Pods has more than {free} x {resource} free."
                        ),
                    },
                    add,
                );
            }
        }
        (
            "Enough GPUs are free on a node, so something else keeps it from running there.".into(),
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
        used.take(SHOWN)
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
                    "status.allocatable",
                    format!(
                        "{requested} of {} x {resource} in use{held}",
                        slot.allocatable
                    ),
                )
            })
            .collect()
    }

    /// A Pod from another version of the same Deployment that holds the same kind of GPU.
    fn older_pod_with_gpu(&self, pod: &ResourceSummary) -> Option<String> {
        let (deployment, version) = deployment_of(pod)?;
        let wanted = &pod_facts(pod)?.requests;
        let holders = self.overview.nodes.iter().flat_map(|n| &n.pods);
        let mut same = holders.filter(|holder| {
            let other = self.pods.get(holder.target.uid.as_str());
            holder.target.namespace == pod.resource_ref.namespace
                && holder.requests.keys().any(|r| wanted.contains_key(r))
                && other
                    .and_then(|other| deployment_of(other))
                    .is_some_and(|(name, v)| name == deployment && v != version)
        });
        same.next().map(|holder| holder.target.name.clone())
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
        let (reason, may_stop) = match &service.gpu {
            Some(GpuFacts::Service {
                not_ready_reason,
                scales_to_zero,
                ..
            }) => (not_ready_reason.clone(), *scales_to_zero),
            _ => (None, false),
        };
        let pods = row.pods.as_ref();
        let is_new = service
            .age_seconds
            .is_some_and(|age| age < SERVICE_SETUP_SECONDS);
        let is_idle = may_stop && pods.is_some_and(|p| p.total == 0);
        let mut own = self.pods.values().filter(|p| belongs_to(p, service));
        if service.relations.terminating
            || (row.load_failure.is_none() && (is_new || is_idle))
            || own.any(|p| explained.contains(&p.resource_ref.uid.as_str()))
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
                "It has no Pods.".into(),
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
        let software = broken.iter().map(|(p, pod)| {
            let reason = pod.containers.iter().find_map(|c| c.reason.as_deref());
            let state = reason.unwrap_or(match p.status_label.as_str() {
                "Running" => "Not ready",
                other => other,
            });
            evidence(
                &format!("{} {}", p.role, full_name(&p.target)),
                "status",
                state.to_string(),
            )
        });
        let software: Vec<_> = software.collect();

        let count = |counts: &GpuCounts| counts.values().sum::<i64>();
        let has_plugin = node.platform.iter().any(|p| p.role == "Device plugin");
        let is_marked = label(object, "nvidia.com/gpu.present") == Some("true")
            || model_label(object).is_some();
        // Kubernetes keeps the name of a resource with the number 0 after its plugin is gone.
        // Without that and a plugin, GPUs may be handed out in another way.
        let should_offer = has_plugin || (is_marked && !capacity.is_empty());
        let is_new = object
            .age_seconds
            .is_some_and(|age| age < NODE_SETUP_SECONDS);
        if count(allocatable) == 0 {
            if !should_offer || is_new {
                return Vec::new();
            }
            let mut facts = vec![evidence(
                "Node status",
                "status.allocatable",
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
                "Check the device plugin and the GPU driver on this node. If GPUs are handed out by Dynamic Resource Allocation instead, this is expected.",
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
                    "status.allocatable / status.capacity",
                    unusable.join(", "),
                )],
                "The device plugin reports these GPUs as unhealthy. Open its logs, and look for driver errors (XID) in the system log of the node.",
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

fn pod_facts(pod: &ResourceSummary) -> Option<&PodGpuFacts> {
    match &pod.gpu {
        Some(GpuFacts::Pod(facts)) => Some(facts),
        _ => None,
    }
}

/// The name of the Deployment that a Pod comes from, and the version of its template.
fn deployment_of(pod: &ResourceSummary) -> Option<(&str, &str)> {
    let version = label(pod, "pod-template-hash")?;
    let set = pod.owner_refs.iter().find(|o| o.kind == "ReplicaSet")?;
    let name = set.name.strip_suffix(version)?.strip_suffix('-')?;
    Some((name, version))
}

fn describe(requests: &GpuCounts) -> String {
    let each = requests
        .iter()
        .map(|(name, count)| format!("{count} x {name}"));
    each.collect::<Vec<_>>().join(" and ")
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
