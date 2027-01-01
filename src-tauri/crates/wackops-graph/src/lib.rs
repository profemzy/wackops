use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::Instant;
use wackops_domain::{
    ContextId, DependencyGraph, EdgeKind, EventSummary, FindingCategory, FindingEvidence,
    FindingSeverity, GraphNode, HealthStatus, IncidentFinding, NamespaceScope, ResourceSummary,
    TypedEdge,
};

/// Build a deterministic dependency graph strictly from verified Kubernetes object fields.
/// Never invents edges from naming conventions and never labels Node-hosted Pods as "upstream callers".
pub fn build_dependency_graph(
    context_id: ContextId,
    scope: NamespaceScope,
    resources: &[ResourceSummary],
) -> DependencyGraph {
    let start = Instant::now();
    let mut by_uid: HashMap<&str, &ResourceSummary> = HashMap::with_capacity(resources.len());
    let mut by_kind_ns_name: HashMap<(&str, Option<&str>, &str), &ResourceSummary> =
        HashMap::with_capacity(resources.len());

    for r in resources {
        by_uid.insert(r.resource_ref.uid.as_str(), r);
        by_kind_ns_name.insert(
            (
                r.resource_ref.kind.as_str(),
                r.resource_ref.namespace.as_deref(),
                r.resource_ref.name.as_str(),
            ),
            r,
        );
    }

    let mut edges: Vec<TypedEdge> = Vec::new();
    let mut seen_edges: HashSet<(String, String, &'static str)> = HashSet::new();

    for r in resources {
        let src_uid = &r.resource_ref.uid;
        let src_kind = r.resource_ref.kind.as_str();
        let src_ns = r.resource_ref.namespace.as_deref();
        let src_label = format_node_label(r);

        // 1. ownerReferences[].uid -> Child -> Owner
        for owner in &r.owner_refs {
            if let Some(target) = by_uid.get(owner.uid.as_str()).or_else(|| {
                by_kind_ns_name.get(&(owner.kind.as_str(), src_ns, owner.name.as_str()))
            }) {
                let key = (src_uid.clone(), target.resource_ref.uid.clone(), "ownerRef");
                if seen_edges.insert(key) {
                    edges.push(TypedEdge {
                        id: format!("owner:{}:{}", src_uid, target.resource_ref.uid),
                        source_uid: src_uid.clone(),
                        target_uid: target.resource_ref.uid.clone(),
                        source_label: src_label.clone(),
                        target_label: format_node_label(target),
                        source_kind: r.resource_ref.kind.clone(),
                        target_kind: target.resource_ref.kind.clone(),
                        edge_kind: EdgeKind::OwnerRef,
                        provenance_field: "metadata.ownerReferences[].uid".to_string(),
                        provenance_detail: format!(
                            "{} owned by {} {}",
                            r.resource_ref.name, target.resource_ref.kind, target.resource_ref.name
                        ),
                    });
                }
            }
        }

        // 2. Pod spec.nodeName -> Pod scheduled on Node (dependants hosted on Node)
        if src_kind == "Pod"
            && let Some(node_name) = r.node_name.as_deref()
            && let Some(node) = by_kind_ns_name.get(&("Node", None, node_name))
        {
            let key = (
                src_uid.clone(),
                node.resource_ref.uid.clone(),
                "scheduledOn",
            );
            if seen_edges.insert(key) {
                edges.push(TypedEdge {
                    id: format!("sched:{}:{}", src_uid, node.resource_ref.uid),
                    source_uid: src_uid.clone(),
                    target_uid: node.resource_ref.uid.clone(),
                    source_label: src_label.clone(),
                    target_label: format_node_label(node),
                    source_kind: "Pod".to_string(),
                    target_kind: "Node".to_string(),
                    edge_kind: EdgeKind::ScheduledOn,
                    provenance_field: "spec.nodeName".to_string(),
                    provenance_detail: format!(
                        "Pod {} hosted on Node {}",
                        r.resource_ref.name, node_name
                    ),
                });
            }
        }

        // 3. Config / Secret / PVC / ServiceAccount references
        for cfg in &r.config_refs {
            if let Some(target) =
                by_kind_ns_name.get(&(cfg.kind.as_str(), src_ns, cfg.name.as_str()))
            {
                let key = (
                    src_uid.clone(),
                    target.resource_ref.uid.clone(),
                    "configRef",
                );
                if seen_edges.insert(key) {
                    edges.push(TypedEdge {
                        id: format!("cfg:{}:{}", src_uid, target.resource_ref.uid),
                        source_uid: src_uid.clone(),
                        target_uid: target.resource_ref.uid.clone(),
                        source_label: src_label.clone(),
                        target_label: format_node_label(target),
                        source_kind: r.resource_ref.kind.clone(),
                        target_kind: target.resource_ref.kind.clone(),
                        edge_kind: EdgeKind::ConfigRef,
                        provenance_field: cfg.provenance_field.clone(),
                        provenance_detail: format!(
                            "{} references {} {}",
                            r.resource_ref.name, cfg.kind, cfg.name
                        ),
                    });
                }
            }
        }

        // 4. Ingress -> Service backends
        if src_kind == "Ingress" {
            for svc_name in &r.ingress_backends {
                if let Some(svc) = by_kind_ns_name.get(&("Service", src_ns, svc_name.as_str())) {
                    let key = (
                        src_uid.clone(),
                        svc.resource_ref.uid.clone(),
                        "ingressBackend",
                    );
                    if seen_edges.insert(key) {
                        edges.push(TypedEdge {
                            id: format!("ing:{}:{}", src_uid, svc.resource_ref.uid),
                            source_uid: src_uid.clone(),
                            target_uid: svc.resource_ref.uid.clone(),
                            source_label: src_label.clone(),
                            target_label: format_node_label(svc),
                            source_kind: "Ingress".to_string(),
                            target_kind: "Service".to_string(),
                            edge_kind: EdgeKind::IngressBackend,
                            provenance_field: "spec.rules[].http.paths[].backend.service.name"
                                .to_string(),
                            provenance_detail: format!(
                                "Ingress {} routes to Service {}",
                                r.resource_ref.name, svc_name
                            ),
                        });
                    }
                }
            }
        }
    }

    // 5. Service spec.selector -> matching Pods in same namespace
    let pods_by_ns: HashMap<Option<&str>, Vec<&ResourceSummary>> = {
        let mut map: HashMap<Option<&str>, Vec<&ResourceSummary>> = HashMap::new();
        for r in resources {
            if r.resource_ref.kind == "Pod" {
                map.entry(r.resource_ref.namespace.as_deref())
                    .or_default()
                    .push(r);
            }
        }
        map
    };

    for svc in resources
        .iter()
        .filter(|r| r.resource_ref.kind == "Service" && !r.selector.is_empty())
    {
        if let Some(ns_pods) = pods_by_ns.get(&svc.resource_ref.namespace.as_deref()) {
            for pod in ns_pods {
                let matches_all = svc
                    .selector
                    .iter()
                    .all(|(k, v)| pod.labels.get(k).is_some_and(|pv| pv == v));
                if matches_all {
                    let key = (
                        svc.resource_ref.uid.clone(),
                        pod.resource_ref.uid.clone(),
                        "serviceSelector",
                    );
                    if seen_edges.insert(key) {
                        edges.push(TypedEdge {
                            id: format!("svc:{}:{}", svc.resource_ref.uid, pod.resource_ref.uid),
                            source_uid: svc.resource_ref.uid.clone(),
                            target_uid: pod.resource_ref.uid.clone(),
                            source_label: format_node_label(svc),
                            target_label: format_node_label(pod),
                            source_kind: "Service".to_string(),
                            target_kind: "Pod".to_string(),
                            edge_kind: EdgeKind::ServiceSelector,
                            provenance_field: "Service.spec.selector → Pod.metadata.labels"
                                .to_string(),
                            provenance_detail: format!(
                                "Service {} selects Pod {}",
                                svc.resource_ref.name, pod.resource_ref.name
                            ),
                        });
                    }
                }
            }
        }
    }

    // Layered column layout: deterministic, O(N), safe for 2,000+ nodes.
    let mut columns: BTreeMap<usize, Vec<&ResourceSummary>> = BTreeMap::new();
    for r in resources {
        let col = kind_column_index(&r.resource_ref.kind);
        columns.entry(col).or_default().push(r);
    }

    let mut nodes: Vec<GraphNode> = Vec::with_capacity(resources.len());
    for (col, mut col_items) in columns {
        col_items.sort_by(|a, b| a.resource_ref.name.cmp(&b.resource_ref.name));
        let x = 80.0 + (col as f32) * 260.0;
        for (idx, r) in col_items.into_iter().enumerate() {
            let y = 70.0 + (idx as f32) * 76.0;
            nodes.push(GraphNode {
                uid: r.resource_ref.uid.clone(),
                api_version: r.resource_ref.api_version.clone(),
                kind: r.resource_ref.kind.clone(),
                plural: r.resource_ref.plural.clone(),
                name: r.resource_ref.name.clone(),
                namespace: r.resource_ref.namespace.clone(),
                health: r.health,
                status_label: r.status_label.clone(),
                x,
                y,
            });
        }
    }

    DependencyGraph {
        context_id,
        scope,
        nodes,
        edges,
        layout_ms: start.elapsed().as_millis() as u64,
    }
}

fn format_node_label(r: &ResourceSummary) -> String {
    match &r.resource_ref.namespace {
        Some(ns) => format!("{}/{}/{}", r.resource_ref.kind, ns, r.resource_ref.name),
        None => format!("{}/{}", r.resource_ref.kind, r.resource_ref.name),
    }
}

fn kind_column_index(kind: &str) -> usize {
    match kind {
        "Ingress" => 0,
        "Service" => 1,
        "Deployment" | "StatefulSet" | "DaemonSet" | "Job" | "CronJob" => 2,
        "ReplicaSet" => 3,
        "Pod" => 4,
        "ConfigMap" | "Secret" | "PersistentVolumeClaim" | "ServiceAccount" => 5,
        "Node" => 6,
        _ => 3,
    }
}

fn infer_api_version_for_kind(kind: &str) -> &'static str {
    match kind {
        "Deployment" | "ReplicaSet" | "StatefulSet" | "DaemonSet" => "apps/v1",
        "Job" | "CronJob" => "batch/v1",
        "Ingress" | "NetworkPolicy" => "networking.k8s.io/v1",
        "Role" | "ClusterRole" | "RoleBinding" | "ClusterRoleBinding" => {
            "rbac.authorization.k8s.io/v1"
        }
        "StorageClass" => "storage.k8s.io/v1",
        "HorizontalPodAutoscaler" => "autoscaling/v2",
        _ => "v1",
    }
}

fn infer_plural_for_kind(kind: &str) -> String {
    match kind {
        "Ingress" => "ingresses".to_string(),
        "NetworkPolicy" => "networkpolicies".to_string(),
        "StorageClass" => "storageclasses".to_string(),
        "Endpoints" => "endpoints".to_string(),
        other => format!("{}s", other.to_ascii_lowercase()),
    }
}

/// Kubernetes repeats the Warning event of a lasting problem at least every 5 minutes, and regards a
/// container as recovered after 10 minutes without a crash.
const QUIET_MINUTES_UNTIL_OVER: i64 = 10;

/// Why the problem behind a Warning event is over, or `None` if it may still last.
fn why_over(
    event: &EventSummary,
    involved: Option<&ResourceSummary>,
    kind_is_complete: bool,
) -> Option<String> {
    let kind = &event.involved_kind;
    let last_seen = event
        .last_seen
        .as_deref()
        .and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok());
    if let Some(r) = involved {
        let is_pod = kind == "Pod";
        let start_check = event.reason == "Unhealthy"
            && ["Readiness probe", "Startup probe"]
                .iter()
                .any(|probe| event.message.starts_with(probe));
        if last_seen.is_some_and(|seen| r.created_at.is_some_and(|created| created > seen)) {
            return Some(format!("A new {kind} with this name has replaced it."));
        }
        if matches!(r.status_label.as_str(), "Succeeded" | "Complete") {
            return Some(format!("The {kind} has completed."));
        }
        if is_pod && event.reason == "FailedScheduling" && r.node_name.is_some() {
            return Some("The Pod has a node now.".to_string());
        }
        if r.health == HealthStatus::Danger || (is_pod && r.health == HealthStatus::Warning) {
            return None;
        }
        if is_pod && r.health == HealthStatus::Healthy && start_check {
            return Some("The Pod passes this check now.".to_string());
        }
    } else if kind_is_complete {
        return Some(format!("The {kind} no longer exists."));
    }
    let quiet = (chrono::Utc::now() - last_seen?.to_utc()).num_minutes();
    (quiet >= QUIET_MINUTES_UNTIL_OVER).then(|| format!("Not seen again for {quiet} minutes."))
}

/// Analyze real runtime incidents separately from hygiene advice.
/// Deduplicates by (resource UID, reason key), suppresses superseded failed CronJob pods
/// when a newer Job from the same CronJob has already succeeded, and cites exact evidence.
/// `complete_kinds` are the kinds of which `resources` has every current object in scope.
pub fn analyze_incidents(
    resources: &[ResourceSummary],
    events: &[EventSummary],
    complete_kinds: &[&str],
) -> Vec<IncidentFinding> {
    let mut findings: Vec<IncidentFinding> = Vec::new();
    let mut dedup: HashSet<String> = HashSet::new();

    // Build CronJob -> latest succeeded Job timestamp map and Job -> (CronJob, created_at, completed) lookup
    // so historical Terminated/Error pods retained by ttlSecondsAfterFinished are suppressed once
    // a newer scheduled run (or retry of the same Job) succeeds.
    type JobCronOwner<'a> = (&'a str, Option<chrono::DateTime<chrono::Utc>>, bool);
    type JobCronUidOwner<'a> = (&'a str, &'a str, Option<chrono::DateTime<chrono::Utc>>, bool);
    let mut job_to_cronjob_by_uid: HashMap<&str, JobCronUidOwner<'_>> = HashMap::new();
    let mut job_to_cronjob_by_name: HashMap<(&str, &str), JobCronOwner<'_>> = HashMap::new();
    let mut cronjob_latest_success: HashMap<(&str, &str), chrono::DateTime<chrono::Utc>> = HashMap::new();

    for r in resources {
        if r.resource_ref.kind != "Job" {
            continue;
        }
        let ns = r.resource_ref.namespace.as_deref().unwrap_or("");
        if let Some(cj_owner) = r.owner_refs.iter().find(|o| o.kind == "CronJob") {
            let cj_name = cj_owner.name.as_str();
            let job_complete = r.status_label == "Complete";
            job_to_cronjob_by_uid.insert(
                r.resource_ref.uid.as_str(),
                (ns, cj_name, r.created_at, job_complete),
            );
            job_to_cronjob_by_name.insert(
                (ns, r.resource_ref.name.as_str()),
                (cj_name, r.created_at, job_complete),
            );
            if job_complete
                && let Some(ts) = r.created_at
            {
                cronjob_latest_success
                    .entry((ns, cj_name))
                    .and_modify(|prev| {
                        if ts > *prev {
                            *prev = ts;
                        }
                    })
                    .or_insert(ts);
            }
        }
    }

    // Fallback: also infer newer succeeded CronJob runs from Succeeded Pods owned by sibling Jobs
    // of the same CronJob when Job status wasn't updated yet or only Pods + Jobs are present.
    for r in resources {
        if r.resource_ref.kind != "Pod" || r.status_label != "Succeeded" {
            continue;
        }
        let ns = r.resource_ref.namespace.as_deref().unwrap_or("");
        if let Some(job_owner) = r.owner_refs.iter().find(|o| o.kind == "Job")
            && let Some((cj_name, job_created, _)) = job_to_cronjob_by_uid
                .get(job_owner.uid.as_str())
                .map(|(_, cj, ts, ok)| (*cj, *ts, *ok))
                .or_else(|| {
                    job_to_cronjob_by_name
                        .get(&(ns, job_owner.name.as_str()))
                        .copied()
                })
            && let Some(ts) = job_created.or(r.created_at)
        {
            cronjob_latest_success
                .entry((ns, cj_name))
                .and_modify(|prev| {
                    if ts > *prev {
                        *prev = ts;
                    }
                })
                .or_insert(ts);
        }
    }

    let is_superseded_cronjob_job = |ns: &str, job_name: &str| -> bool {
        let Some((cj_name, job_created, job_complete)) =
            job_to_cronjob_by_name.get(&(ns, job_name)).copied()
        else {
            return false;
        };
        if job_complete {
            return true;
        }
        let Some(&latest_ok) = cronjob_latest_success.get(&(ns, cj_name)) else {
            return false;
        };
        job_created.is_some_and(|failed_ts| latest_ok > failed_ts)
    };

    let is_superseded_cronjob_pod = |pod: &ResourceSummary| -> bool {
        let ns = pod.resource_ref.namespace.as_deref().unwrap_or("");
        let Some(job_owner) = pod.owner_refs.iter().find(|o| o.kind == "Job") else {
            return false;
        };
        let Some((cj_name, job_created, job_complete)) = job_to_cronjob_by_uid
            .get(job_owner.uid.as_str())
            .map(|(_, cj, ts, ok)| (*cj, *ts, *ok))
            .or_else(|| {
                job_to_cronjob_by_name
                    .get(&(ns, job_owner.name.as_str()))
                    .copied()
            })
        else {
            return false;
        };
        if job_complete {
            return true;
        }
        let Some(&latest_ok) = cronjob_latest_success.get(&(ns, cj_name)) else {
            return false;
        };
        let Some(failed_ts) = job_created.or(pod.created_at) else {
            return false;
        };
        latest_ok > failed_ts
    };

    let mut superseded_cronjob_pods: HashSet<(&str, &str)> = HashSet::new();
    for r in resources {
        if r.resource_ref.kind == "Pod" && is_superseded_cronjob_pod(r) {
            let ns = r.resource_ref.namespace.as_deref().unwrap_or("");
            superseded_cronjob_pods.insert((ns, r.resource_ref.name.as_str()));
        }
    }

    for r in resources {
        let kind = r.resource_ref.kind.as_str();
        let uid = r.resource_ref.uid.as_str();

        // Runtime Pod incidents
        if kind == "Pod" {
            let superseded_cronjob = is_superseded_cronjob_pod(r);
            for c in &r.containers {
                if let Some(reason) = c.reason.as_deref() {
                    // Suppress historical Terminated/Error pods belonging to an older CronJob run
                    // once a newer Job from the same CronJob has succeeded.
                    let is_terminated_error =
                        c.state == "Terminated" && matches!(reason, "Error" | "OOMKilled");
                    if superseded_cronjob && is_terminated_error {
                        continue;
                    }
                    let sev = match reason {
                        "CrashLoopBackOff" | "OOMKilled" | "ImagePullBackOff" | "ErrImagePull" => {
                            Some(FindingSeverity::Critical)
                        }
                        "CreateContainerConfigError" | "CreateContainerError" | "Error" => {
                            Some(FindingSeverity::Warning)
                        }
                        _ => None,
                    };
                    if let Some(severity) = sev {
                        let key = format!("incident:{uid}:{reason}");
                        if dedup.insert(key.clone()) {
                            let guidance = match reason {
                                "OOMKilled" => {
                                    "Inspect previous container logs and memory usage; consider raising the container memory limit or fixing memory growth."
                                }
                                "CrashLoopBackOff" => {
                                    "Open previous container logs and pod events to inspect the exit reason before restarting."
                                }
                                "ImagePullBackOff" | "ErrImagePull" => {
                                    "Verify the container image tag, registry reachability, and imagePullSecrets in this namespace."
                                }
                                _ => {
                                    "Inspect pod events and container configuration for the failing condition."
                                }
                            };
                            findings.push(IncidentFinding {
                                id: key,
                                category: FindingCategory::Incident,
                                severity,
                                title: format!("{reason} in container {}", c.name),
                                summary: format!(
                                    "Pod {} has container {} in state {} ({} restarts).",
                                    r.resource_ref.name, c.name, reason, c.restarts
                                ),
                                target: r.resource_ref.clone(),
                                evidence: vec![FindingEvidence {
                                    source: "Pod containerStatus".to_string(),
                                    field: format!("status.containerStatuses[{}].state", c.name),
                                    message: format!(
                                        "state={}, reason={}, restarts={}",
                                        c.state, reason, c.restarts
                                    ),
                                    observed_at: r.created_at.map(|t| t.to_rfc3339()),
                                }],
                                guidance: guidance.to_string(),
                                is_heuristic_advice: false,
                                first_seen: r.created_at.map(|t| t.to_rfc3339()),
                                last_seen: None,
                                occurrence_count: c.restarts.max(1) as u32,
                            });
                        }
                    }
                }

                // Hygiene advice: separate from incidents, Info severity only.
                if !c.has_memory_limit {
                    let key = format!("hygiene:{uid}:no-mem-limit:{}", c.name);
                    if dedup.insert(key.clone()) {
                        findings.push(IncidentFinding {
                            id: key,
                            category: FindingCategory::Hygiene,
                            severity: FindingSeverity::Info,
                            title: format!("Container {} has no memory limit", c.name),
                            summary: format!(
                                "Pod {} container {} does not declare resources.limits.memory.",
                                r.resource_ref.name, c.name
                            ),
                            target: r.resource_ref.clone(),
                            evidence: vec![FindingEvidence {
                                source: "Pod spec".to_string(),
                                field: format!("spec.containers[{}].resources.limits.memory", c.name),
                                message: "Field absent on container spec.".to_string(),
                                observed_at: None,
                            }],
                            guidance: "Advisory hygiene check: setting a memory limit reduces noisy-neighbor OOM risk on shared nodes.".to_string(),
                            is_heuristic_advice: true,
                            first_seen: None,
                            last_seen: None,
                            occurrence_count: 1,
                        });
                    }
                }

                if c.image.ends_with(":latest") || !c.image.contains(':') {
                    let key = format!("hygiene:{uid}:mutable-tag:{}", c.name);
                    if dedup.insert(key.clone()) {
                        findings.push(IncidentFinding {
                            id: key,
                            category: FindingCategory::Hygiene,
                            severity: FindingSeverity::Info,
                            title: format!("Mutable image tag on {}", c.name),
                            summary: format!(
                                "Container {} uses image '{}' without an immutable version or digest.",
                                c.name, c.image
                            ),
                            target: r.resource_ref.clone(),
                            evidence: vec![FindingEvidence {
                                source: "Pod spec".to_string(),
                                field: format!("spec.containers[{}].image", c.name),
                                message: c.image.clone(),
                                observed_at: None,
                            }],
                            guidance: "Advisory hygiene check: pin an explicit release tag or image digest for repeatable rollouts.".to_string(),
                            is_heuristic_advice: true,
                            first_seen: None,
                            last_seen: None,
                            occurrence_count: 1,
                        });
                    }
                }
            }
        }

        // Degraded workloads
        if matches!(kind, "Deployment" | "StatefulSet" | "DaemonSet")
            && let (Some(desired), Some(ready)) = (r.replicas_desired, r.replicas_ready)
            && desired > 0
            && ready < desired
        {
            let key = format!("incident:{uid}:unavailable-replicas");
            if dedup.insert(key.clone()) {
                findings.push(IncidentFinding {
                    id: key,
                    category: FindingCategory::Incident,
                    severity: if ready == 0 {
                        FindingSeverity::Critical
                    } else {
                        FindingSeverity::Warning
                    },
                    title: format!("{kind} {} has unavailable replicas", r.resource_ref.name),
                    summary: format!(
                        "{ready} of {desired} desired replicas are ready."
                    ),
                    target: r.resource_ref.clone(),
                    evidence: vec![FindingEvidence {
                        source: format!("{kind} status"),
                        field: "status.readyReplicas / spec.replicas".to_string(),
                        message: format!("ready={ready}, desired={desired}"),
                        observed_at: r.created_at.map(|t| t.to_rfc3339()),
                    }],
                    guidance: "Inspect owned Pods and recent Events to determine why replicas are not Ready.".to_string(),
                    is_heuristic_advice: false,
                    first_seen: r.created_at.map(|t| t.to_rfc3339()),
                    last_seen: None,
                    occurrence_count: (desired - ready).max(1) as u32,
                });
            }
        }

        // Unhealthy Node
        if kind == "Node" && r.health == HealthStatus::Danger {
            let key = format!("incident:{uid}:node-not-ready");
            if dedup.insert(key.clone()) {
                findings.push(IncidentFinding {
                    id: key,
                    category: FindingCategory::Incident,
                    severity: FindingSeverity::Critical,
                    title: format!("Node {} is {}", r.resource_ref.name, r.status_label),
                    summary: format!(
                        "Node {} reported unhealthy condition {}.",
                        r.resource_ref.name, r.status_label
                    ),
                    target: r.resource_ref.clone(),
                    evidence: vec![FindingEvidence {
                        source: "Node status".to_string(),
                        field: "status.conditions".to_string(),
                        message: r.status_label.clone(),
                        observed_at: r.created_at.map(|t| t.to_rfc3339()),
                    }],
                    guidance: "Inspect Node conditions, kubelet health, and hosted Pods scheduled on this Node.".to_string(),
                    is_heuristic_advice: false,
                    first_seen: r.created_at.map(|t| t.to_rfc3339()),
                    last_seen: None,
                    occurrence_count: 1,
                });
            }
        }
    }

    // Correlate Warning Kubernetes Events
    let mut resource_by_key: HashMap<(&str, Option<&str>, &str), &ResourceSummary> = HashMap::new();
    for r in resources {
        resource_by_key.insert(
            (
                r.resource_ref.kind.as_str(),
                r.resource_ref.namespace.as_deref(),
                r.resource_ref.name.as_str(),
            ),
            r,
        );
    }

    for ev in events.iter().filter(|e| e.event_type == "Warning") {
        let ev_ns = ev.involved_namespace.as_deref().unwrap_or("");
        if (ev.involved_kind == "Pod"
            && superseded_cronjob_pods.contains(&(ev_ns, ev.involved_name.as_str())))
            || (ev.involved_kind == "Job"
                && is_superseded_cronjob_job(ev_ns, ev.involved_name.as_str()))
        {
            continue;
        }
        let key = format!(
            "event:{}:{}:{}:{}",
            ev.involved_kind,
            ev.involved_namespace.as_deref().unwrap_or("_"),
            ev.involved_name,
            ev.reason
        );
        if dedup.insert(key.clone()) {
            let involved = resource_by_key
                .get(&(
                    ev.involved_kind.as_str(),
                    ev.involved_namespace.as_deref(),
                    ev.involved_name.as_str(),
                ))
                .copied();
            let over = why_over(
                ev,
                involved,
                complete_kinds.contains(&ev.involved_kind.as_str()),
            );
            let target = involved
                .map(|r| r.resource_ref.clone())
                .unwrap_or_else(|| wackops_domain::ResourceRef {
                    context_id: resources
                        .first()
                        .map(|r| r.resource_ref.context_id.clone())
                        .unwrap_or_else(|| ContextId::new("unknown")),
                    api_version: infer_api_version_for_kind(&ev.involved_kind).to_string(),
                    kind: ev.involved_kind.clone(),
                    plural: infer_plural_for_kind(&ev.involved_kind),
                    namespace: ev.involved_namespace.clone(),
                    name: ev.involved_name.clone(),
                    uid: ev.uid.clone(),
                    resource_version: None,
                });
            findings.push(IncidentFinding {
                id: key,
                category: if over.is_some() {
                    FindingCategory::Past
                } else {
                    FindingCategory::Incident
                },
                severity: if ev.reason == "FailedScheduling" || ev.reason == "OOMKilling" {
                    FindingSeverity::Critical
                } else {
                    FindingSeverity::Warning
                },
                title: format!("{}: {} {}", ev.reason, ev.involved_kind, ev.involved_name),
                summary: ev.message.clone(),
                target,
                evidence: vec![FindingEvidence {
                    source: "Kubernetes Event".to_string(),
                    field: format!("Warning/{}", ev.reason),
                    message: ev.message.clone(),
                    observed_at: ev.last_seen.clone().or_else(|| ev.first_seen.clone()),
                }],
                guidance: over.unwrap_or_else(|| "Review the involved object conditions, YAML spec, and container logs for the root cause.".to_string()),
                is_heuristic_advice: false,
                first_seen: ev.first_seen.clone(),
                last_seen: ev.last_seen.clone(),
                occurrence_count: ev.count.max(1) as u32,
            });
        }
    }

    findings.sort_by(|a, b| {
        let cat_ord = |c: FindingCategory| match c {
            FindingCategory::Incident => 0,
            FindingCategory::Past => 1,
            FindingCategory::Hygiene => 2,
        };
        cat_ord(a.category)
            .cmp(&cat_ord(b.category))
            .then_with(|| a.severity.cmp(&b.severity))
            .then_with(|| b.occurrence_count.cmp(&a.occurrence_count))
    });
    findings
}

#[cfg(test)]
mod tests {
    use super::*;
    use wackops_domain::{ContainerSummary, OwnerRefSummary, ResourceRef};

    fn make_resource(kind: &str, ns: Option<&str>, name: &str, uid: &str) -> ResourceSummary {
        ResourceSummary {
            resource_ref: ResourceRef {
                context_id: ContextId::new("ctx-1"),
                api_version: "v1".into(),
                kind: kind.into(),
                plural: format!("{}s", kind.to_lowercase()),
                namespace: ns.map(String::from),
                name: name.into(),
                uid: uid.into(),
                resource_version: Some("1".into()),
            },
            status_label: "Running".into(),
            health: HealthStatus::Healthy,
            created_at: None,
            age_seconds: Some(120),
            labels: BTreeMap::new(),
            annotations: BTreeMap::new(),
            owner_refs: Vec::new(),
            summary_fields: BTreeMap::new(),
            replicas_desired: None,
            replicas_ready: None,
            replicas_available: None,
            replicas_updated: None,
            restarts: None,
            node_name: None,
            pod_ip: None,
            containers: Vec::new(),
            selector: BTreeMap::new(),
            config_refs: Vec::new(),
            ingress_backends: Vec::new(),
        }
    }

    #[test]
    fn builds_typed_edges_with_exact_provenance() {
        let node = make_resource("Node", None, "worker-1", "uid-node-1");
        let mut pod = make_resource("Pod", Some("app"), "web-0", "uid-pod-1");
        pod.node_name = Some("worker-1".into());
        pod.labels.insert("app".into(), "web".into());
        pod.owner_refs.push(OwnerRefSummary {
            api_version: "apps/v1".into(),
            kind: "ReplicaSet".into(),
            name: "web-rs".into(),
            uid: "uid-rs-1".into(),
        });
        let rs = make_resource("ReplicaSet", Some("app"), "web-rs", "uid-rs-1");
        let mut svc = make_resource("Service", Some("app"), "web-svc", "uid-svc-1");
        svc.selector.insert("app".into(), "web".into());

        let graph = build_dependency_graph(
            ContextId::new("ctx-1"),
            NamespaceScope::Single {
                namespace: "app".into(),
            },
            &[node, pod, rs, svc],
        );
        assert_eq!(graph.edges.len(), 3);
        let sched = graph
            .edges
            .iter()
            .find(|e| e.edge_kind == EdgeKind::ScheduledOn)
            .unwrap();
        assert_eq!(sched.provenance_field, "spec.nodeName");
        assert!(sched.provenance_detail.contains("hosted on Node worker-1"));
        assert!(!sched.provenance_detail.to_lowercase().contains("caller"));
    }

    #[test]
    fn separates_oom_incident_from_missing_memory_limit_hygiene() {
        let mut pod = make_resource("Pod", Some("prod"), "api-7f", "uid-pod-oom");
        pod.containers.push(ContainerSummary {
            name: "api".into(),
            image: "ghcr.io/example/api:latest".into(),
            ready: false,
            state: "Terminated".into(),
            reason: Some("OOMKilled".into()),
            last_termination: None,
            restarts: 5,
            is_init: false,
            has_memory_limit: false,
            has_cpu_request: true,
            cpu_request: Some("100m".into()),
            cpu_limit: None,
            memory_request: Some("128Mi".into()),
            memory_limit: None,
        });
        let findings = analyze_incidents(&[pod], &[], &[]);
        let incidents: Vec<_> = findings
            .iter()
            .filter(|f| f.category == FindingCategory::Incident)
            .collect();
        let hygiene: Vec<_> = findings
            .iter()
            .filter(|f| f.category == FindingCategory::Hygiene)
            .collect();
        assert_eq!(incidents.len(), 1);
        assert_eq!(incidents[0].severity, FindingSeverity::Critical);
        assert_eq!(hygiene.len(), 2);
        assert!(hygiene.iter().all(|h| h.severity == FindingSeverity::Info));
    }

    #[test]
    fn suppresses_superseded_failed_cronjob_pod_when_newer_run_succeeded() {
        let now = chrono::Utc::now();
        let mut old_job = make_resource("Job", Some("monitoring"), "gitops-29977882", "uid-job-old");
        old_job.status_label = "Failed".into();
        old_job.health = HealthStatus::Danger;
        old_job.created_at = Some(now - chrono::Duration::hours(17));
        old_job.owner_refs.push(OwnerRefSummary {
            api_version: "batch/v1".into(),
            kind: "CronJob".into(),
            name: "gitops-health".into(),
            uid: "uid-cj-1".into(),
        });

        let mut new_job = make_resource("Job", Some("monitoring"), "gitops-29978900", "uid-job-new");
        new_job.status_label = "Complete".into();
        new_job.health = HealthStatus::Healthy;
        new_job.created_at = Some(now - chrono::Duration::hours(1));
        new_job.owner_refs.push(OwnerRefSummary {
            api_version: "batch/v1".into(),
            kind: "CronJob".into(),
            name: "gitops-health".into(),
            uid: "uid-cj-1".into(),
        });

        let mut old_pod = make_resource(
            "Pod",
            Some("monitoring"),
            "gitops-29977882-pzcwh",
            "uid-pod-old",
        );
        old_pod.status_label = "Error".into();
        old_pod.health = HealthStatus::Danger;
        old_pod.created_at = Some(now - chrono::Duration::hours(17));
        old_pod.owner_refs.push(OwnerRefSummary {
            api_version: "batch/v1".into(),
            kind: "Job".into(),
            name: "gitops-29977882".into(),
            uid: "uid-job-old".into(),
        });
        old_pod.containers.push(ContainerSummary {
            name: "gitops".into(),
            image: "ghcr.io/example/gitops:1.0.0".into(),
            ready: false,
            state: "Terminated".into(),
            reason: Some("Error".into()),
            last_termination: None,
            restarts: 0,
            is_init: false,
            has_memory_limit: true,
            has_cpu_request: true,
            cpu_request: Some("50m".into()),
            cpu_limit: None,
            memory_request: Some("64Mi".into()),
            memory_limit: Some("128Mi".into()),
        });

        let findings = analyze_incidents(&[old_job, new_job, old_pod], &[], &[]);
        let active: Vec<_> = findings
            .iter()
            .filter(|f| f.category == FindingCategory::Incident)
            .collect();
        assert!(
            active.is_empty(),
            "Superseded failed CronJob pod should not surface as active incident, got {active:?}"
        );
    }

    #[test]
    fn keeps_active_incident_when_latest_cronjob_run_failed() {
        let now = chrono::Utc::now();
        let mut prev_job = make_resource("Job", Some("monitoring"), "gitops-100", "uid-job-prev");
        prev_job.status_label = "Complete".into();
        prev_job.health = HealthStatus::Healthy;
        prev_job.created_at = Some(now - chrono::Duration::hours(5));
        prev_job.owner_refs.push(OwnerRefSummary {
            api_version: "batch/v1".into(),
            kind: "CronJob".into(),
            name: "gitops-health".into(),
            uid: "uid-cj-1".into(),
        });

        let mut latest_job = make_resource("Job", Some("monitoring"), "gitops-200", "uid-job-latest");
        latest_job.status_label = "Failed".into();
        latest_job.health = HealthStatus::Danger;
        latest_job.created_at = Some(now - chrono::Duration::minutes(10));
        latest_job.owner_refs.push(OwnerRefSummary {
            api_version: "batch/v1".into(),
            kind: "CronJob".into(),
            name: "gitops-health".into(),
            uid: "uid-cj-1".into(),
        });

        let mut latest_pod = make_resource("Pod", Some("monitoring"), "gitops-200-abc", "uid-pod-latest");
        latest_pod.status_label = "Error".into();
        latest_pod.health = HealthStatus::Danger;
        latest_pod.created_at = Some(now - chrono::Duration::minutes(10));
        latest_pod.owner_refs.push(OwnerRefSummary {
            api_version: "batch/v1".into(),
            kind: "Job".into(),
            name: "gitops-200".into(),
            uid: "uid-job-latest".into(),
        });
        latest_pod.containers.push(ContainerSummary {
            name: "gitops".into(),
            image: "ghcr.io/example/gitops:1.0.0".into(),
            ready: false,
            state: "Terminated".into(),
            reason: Some("Error".into()),
            last_termination: None,
            restarts: 0,
            is_init: false,
            has_memory_limit: true,
            has_cpu_request: true,
            cpu_request: Some("50m".into()),
            cpu_limit: None,
            memory_request: Some("64Mi".into()),
            memory_limit: Some("128Mi".into()),
        });

        let findings = analyze_incidents(&[prev_job, latest_job, latest_pod], &[], &[]);
        let active: Vec<_> = findings
            .iter()
            .filter(|f| f.category == FindingCategory::Incident)
            .collect();
        assert_eq!(
            active.len(),
            1,
            "Latest-run CronJob failure must remain an active incident"
        );
    }

    #[test]
    fn suppresses_warning_events_and_same_job_retry_for_succeeded_cronjob() {
        let now = chrono::Utc::now();
        let mut retried_job = make_resource("Job", Some("monitoring"), "gitops-300", "uid-job-300");
        retried_job.status_label = "Complete".into();
        retried_job.created_at = Some(now - chrono::Duration::minutes(5));
        retried_job.owner_refs.push(OwnerRefSummary {
            api_version: "batch/v1".into(),
            kind: "CronJob".into(),
            name: "gitops-health".into(),
            uid: "uid-cj-1".into(),
        });

        let mut failed_attempt =
            make_resource("Pod", Some("monitoring"), "gitops-300-try1", "uid-pod-try1");
        failed_attempt.status_label = "Error".into();
        failed_attempt.health = HealthStatus::Danger;
        failed_attempt.created_at = Some(now - chrono::Duration::minutes(5));
        failed_attempt.owner_refs.push(OwnerRefSummary {
            api_version: "batch/v1".into(),
            kind: "Job".into(),
            name: "gitops-300".into(),
            uid: "uid-job-300".into(),
        });
        failed_attempt.containers.push(ContainerSummary {
            name: "gitops".into(),
            image: "ghcr.io/example/gitops:1.0.0".into(),
            ready: false,
            state: "Terminated".into(),
            reason: Some("Error".into()),
            last_termination: None,
            restarts: 0,
            is_init: false,
            has_memory_limit: true,
            has_cpu_request: true,
            cpu_request: Some("50m".into()),
            cpu_limit: None,
            memory_request: Some("64Mi".into()),
            memory_limit: Some("128Mi".into()),
        });

        let warn_ev = EventSummary {
            uid: "ev-1".into(),
            event_type: "Warning".into(),
            reason: "BackOff".into(),
            message: "Back-off restarting failed container".into(),
            count: 2,
            first_seen: None,
            last_seen: None,
            involved_kind: "Pod".into(),
            involved_name: "gitops-300-try1".into(),
            involved_namespace: Some("monitoring".into()),
            source_component: Some("kubelet".into()),
        };

        let findings = analyze_incidents(&[retried_job, failed_attempt], &[warn_ev], &[]);
        let active: Vec<_> = findings
            .iter()
            .filter(|f| f.category == FindingCategory::Incident)
            .collect();
        assert!(
            active.is_empty(),
            "Completed CronJob retry pod and its Warning event must be suppressed, got: {active:?}"
        );
    }

    fn warning(kind: &str, name: &str, reason: &str, minutes_ago: i64) -> EventSummary {
        let seen = chrono::Utc::now() - chrono::Duration::minutes(minutes_ago);
        EventSummary {
            uid: format!("ev-{name}-{reason}"),
            event_type: "Warning".into(),
            reason: reason.into(),
            message: "Readiness probe failed: connection refused".into(),
            count: 2,
            first_seen: Some(seen.to_rfc3339()),
            last_seen: Some(seen.to_rfc3339()),
            involved_kind: kind.into(),
            involved_name: name.into(),
            involved_namespace: Some("apps".into()),
            source_component: None,
        }
    }

    #[test]
    fn warnings_are_active_only_while_the_problem_lasts() {
        let now = chrono::Utc::now();
        let pod = |name: &str, status: &str, health, created_minutes_ago: i64| {
            let mut pod = make_resource("Pod", Some("apps"), name, name);
            pod.status_label = status.into();
            pod.health = health;
            pod.created_at = Some(now - chrono::Duration::minutes(created_minutes_ago));
            pod
        };
        let mut placed = pod("placed", "Pending", HealthStatus::Warning, 50);
        placed.node_name = Some("node-1".into());
        let resources = [
            pod("recovered", "Running", HealthStatus::Healthy, 18),
            pod("flapping", "Running", HealthStatus::Healthy, 50),
            pod("replaced", "Running", HealthStatus::Healthy, 5),
            pod("finished", "Succeeded", HealthStatus::Info, 50),
            pod("stuck", "Pending", HealthStatus::Warning, 50),
            placed,
        ];
        let mut unknown_age = warning("HorizontalPodAutoscaler", "no-time", "Failed", 0);
        unknown_age.last_seen = None;
        let events = [
            warning("Pod", "recovered", "Unhealthy", 1),
            warning("Pod", "flapping", "BackOff", 3),
            warning("Pod", "replaced", "BackOff", 6),
            warning("Pod", "finished", "BackOff", 1),
            warning("Pod", "stuck", "FailedScheduling", 40),
            warning("Pod", "placed", "FailedScheduling", 40),
            warning("Pod", "deleted", "Unhealthy", 1),
            warning(
                "HorizontalPodAutoscaler",
                "ended",
                "FailedGetExternalMetric",
                34,
            ),
            warning(
                "HorizontalPodAutoscaler",
                "lasting",
                "FailedGetExternalMetric",
                4,
            ),
            unknown_age,
        ];
        let split = |complete_kinds: &[&str]| {
            let findings = analyze_incidents(&resources, &events, complete_kinds);
            let named = |category| {
                let mut names: Vec<(String, String)> = findings
                    .iter()
                    .filter(|f| f.category == category)
                    .map(|f| (f.target.name.clone(), f.guidance.clone()))
                    .collect();
                names.sort();
                names
            };
            (
                named(FindingCategory::Incident)
                    .into_iter()
                    .map(|(name, _)| name)
                    .collect::<Vec<_>>(),
                named(FindingCategory::Past),
            )
        };

        let (active, past) = split(&["Pod"]);
        assert_eq!(active, ["flapping", "lasting", "no-time", "stuck"]);
        let past: Vec<(&str, &str)> = past.iter().map(|(n, w)| (&**n, &**w)).collect();
        assert_eq!(
            past,
            [
                ("deleted", "The Pod no longer exists."),
                ("ended", "Not seen again for 34 minutes."),
                ("finished", "The Pod has completed."),
                ("placed", "The Pod has a node now."),
                ("recovered", "The Pod passes this check now."),
                ("replaced", "A new Pod with this name has replaced it."),
            ]
        );

        // Without the current list of Pods, a missing one proves nothing
        let (active, _) = split(&[]);
        assert!(active.contains(&"deleted".to_string()));
    }

    #[test]
    fn graph_layout_handles_2000_nodes_and_5000_edges_fast() {
        let mut resources = Vec::with_capacity(2000);
        for i in 0..20 {
            resources.push(make_resource(
                "Node",
                None,
                &format!("node-{i}"),
                &format!("n-{i}"),
            ));
        }
        for i in 0..1980 {
            let mut pod =
                make_resource("Pod", Some("scale"), &format!("pod-{i}"), &format!("p-{i}"));
            pod.node_name = Some(format!("node-{}", i % 20));
            resources.push(pod);
        }
        let graph = build_dependency_graph(
            ContextId::new("ctx-bench"),
            NamespaceScope::AllNamespaces,
            &resources,
        );
        assert_eq!(graph.nodes.len(), 2000);
        assert!(graph.layout_ms < 200, "layout took {}ms", graph.layout_ms);
    }
}
