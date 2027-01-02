use crate::dra::device_object;
use crate::gpu::{condition, node_facts, pod_facts, service_facts, template_facts};
use crate::keda::{scaler_facts, scaler_status};
use crate::kueue::{cluster_queue, local_queue, workload};
use chrono::{DateTime, Utc};
use kube::api::DynamicObject;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use wackops_domain::{
    ConditionSummary, ConfigRefTarget, ContainerSummary, ContainerTermination, ContextId,
    EventSummary, GpuFacts, HealthStatus, MaskedSecretKey, OwnerRefSummary, ResourceDetail,
    ResourceRef, ResourceSummary,
};

/// Secret annotations whose values are safe to show. All others are masked, because deploy tools
/// and platforms store manifest copies and live tokens in Secret annotations.
const VISIBLE_SECRET_ANNOTATION_PREFIXES: [&str; 7] = [
    "argocd.argoproj.io/",
    "kustomize.toolkit.fluxcd.io/",
    "helm.toolkit.fluxcd.io/",
    "meta.helm.sh/",
    "objectset.rio.cattle.io/id",
    "cert-manager.io/",
    "kubernetes.io/service-account.",
];

/// Projects a Kubernetes `DynamicObject` into a canonical `ResourceSummary`.
///
/// Kubernetes `List` responses omit `apiVersion` and `kind` on individual `items[]` entries,
/// leaving `obj.types` as `None`. Callers MUST pass the authoritative `api_version_hint`,
/// `kind_hint`, and `plural` from discovery or the target reference so live objects always
/// carry their real type identity.
pub fn project_dynamic_object(
    context_id: &ContextId,
    api_version_hint: &str,
    kind_hint: &str,
    plural: &str,
    obj: &DynamicObject,
) -> ResourceSummary {
    let api_version = obj
        .types
        .as_ref()
        .map(|t| t.api_version.trim())
        .filter(|s| !s.is_empty())
        .map(String::from)
        .or_else(|| {
            let h = api_version_hint.trim();
            (!h.is_empty()).then(|| h.to_string())
        })
        .unwrap_or_else(|| "v1".to_string());

    let kind = obj
        .types
        .as_ref()
        .map(|t| t.kind.trim())
        .filter(|s| !s.is_empty() && *s != "Unknown")
        .map(String::from)
        .or_else(|| {
            let h = kind_hint.trim();
            (!h.is_empty() && h != "Unknown").then(|| h.to_string())
        })
        .unwrap_or_else(|| "Unknown".to_string());

    let name = obj.metadata.name.clone().unwrap_or_default();
    let namespace = obj.metadata.namespace.clone();
    let uid = obj
        .metadata
        .uid
        .clone()
        .unwrap_or_else(|| format!("{kind}/{}/{name}", namespace.as_deref().unwrap_or("_")));
    let resource_version = obj.metadata.resource_version.clone();

    let created_at = obj
        .metadata
        .creation_timestamp
        .as_ref()
        .and_then(|t| DateTime::parse_from_rfc3339(&t.0.to_string()).ok())
        .map(|dt| dt.with_timezone(&Utc));
    let age_seconds = created_at.map(|ts| (Utc::now() - ts).num_seconds().max(0));

    let labels = obj.metadata.labels.clone().unwrap_or_default();
    let mut annotations = obj.metadata.annotations.clone().unwrap_or_default();
    if kind == "Secret" {
        for (key, value) in &mut annotations {
            if !VISIBLE_SECRET_ANNOTATION_PREFIXES
                .iter()
                .any(|prefix| key.starts_with(prefix))
            {
                *value = "<MASKED>".to_string();
            }
        }
    }
    let owner_refs = obj
        .metadata
        .owner_references
        .clone()
        .unwrap_or_default()
        .into_iter()
        .map(|o| OwnerRefSummary {
            api_version: o.api_version,
            kind: o.kind,
            name: o.name,
            uid: o.uid,
        })
        .collect();

    let data = &obj.data;
    let mut summary_fields = BTreeMap::new();
    let status_label;
    let health;
    let mut replicas_desired = None;
    let mut replicas_ready = None;
    let mut replicas_available = None;
    let mut replicas_updated = None;
    let mut restarts = None;
    let mut node_name = None;
    let mut pod_ip = None;
    let mut containers = Vec::new();
    let mut selector = BTreeMap::new();
    let mut config_refs = Vec::new();
    let mut ingress_backends = Vec::new();
    let mut gpu = None;

    match kind.as_str() {
        "Pod" => {
            gpu = Some(pod_facts(data));
            let phase = str_at(data, &["status", "phase"]).unwrap_or("Unknown");
            let is_terminating = obj.metadata.deletion_timestamp.is_some();
            node_name = str_at(data, &["spec", "nodeName"]).map(String::from);
            pod_ip = str_at(data, &["status", "podIP"]).map(String::from);
            if let Some(qos) = str_at(data, &["status", "qosClass"]) {
                summary_fields.insert("QoS".into(), qos.to_string());
            }

            // Collect container specs & config refs
            struct ContainerSpecMeta {
                has_mem_lim: bool,
                has_cpu_req: bool,
                cpu_req: Option<String>,
                cpu_lim: Option<String>,
                mem_req: Option<String>,
                mem_lim: Option<String>,
                image: String,
                is_init: bool,
            }
            let mut spec_map: BTreeMap<String, ContainerSpecMeta> = BTreeMap::new();
            for (field_name, is_init) in [("containers", false), ("initContainers", true)] {
                if let Some(arr) = data
                    .pointer(&format!("/spec/{field_name}"))
                    .and_then(Value::as_array)
                {
                    for c in arr {
                        let cname = c
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or("container")
                            .to_string();
                        let image = c
                            .get("image")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        let cpu_req = c
                            .pointer("/resources/requests/cpu")
                            .and_then(Value::as_str)
                            .map(String::from);
                        let cpu_lim = c
                            .pointer("/resources/limits/cpu")
                            .and_then(Value::as_str)
                            .map(String::from);
                        let mem_req = c
                            .pointer("/resources/requests/memory")
                            .and_then(Value::as_str)
                            .map(String::from);
                        let mem_lim = c
                            .pointer("/resources/limits/memory")
                            .and_then(Value::as_str)
                            .map(String::from);
                        let has_mem_lim = mem_lim.is_some();
                        let has_cpu_req = cpu_req.is_some();
                        spec_map.insert(
                            cname.clone(),
                            ContainerSpecMeta {
                                has_mem_lim,
                                has_cpu_req,
                                cpu_req,
                                cpu_lim,
                                mem_req,
                                mem_lim,
                                image,
                                is_init,
                            },
                        );

                        if let Some(env_from) = c.get("envFrom").and_then(Value::as_array) {
                            for ef in env_from {
                                if let Some(cm) =
                                    ef.pointer("/configMapRef/name").and_then(Value::as_str)
                                {
                                    config_refs.push(ConfigRefTarget {
                                        kind: "ConfigMap".into(),
                                        name: cm.to_string(),
                                        provenance_field: format!(
                                            "spec.{field_name}[{cname}].envFrom.configMapRef"
                                        ),
                                    });
                                }
                                if let Some(sec) =
                                    ef.pointer("/secretRef/name").and_then(Value::as_str)
                                {
                                    config_refs.push(ConfigRefTarget {
                                        kind: "Secret".into(),
                                        name: sec.to_string(),
                                        provenance_field: format!(
                                            "spec.{field_name}[{cname}].envFrom.secretRef"
                                        ),
                                    });
                                }
                            }
                        }
                        if let Some(envs) = c.get("env").and_then(Value::as_array) {
                            for env in envs {
                                if let Some(cm) = env
                                    .pointer("/valueFrom/configMapKeyRef/name")
                                    .and_then(Value::as_str)
                                {
                                    config_refs.push(ConfigRefTarget {
                                        kind: "ConfigMap".into(),
                                        name: cm.to_string(),
                                        provenance_field: format!(
                                            "spec.{field_name}[{cname}].env.configMapKeyRef"
                                        ),
                                    });
                                }
                                if let Some(sec) = env
                                    .pointer("/valueFrom/secretKeyRef/name")
                                    .and_then(Value::as_str)
                                {
                                    config_refs.push(ConfigRefTarget {
                                        kind: "Secret".into(),
                                        name: sec.to_string(),
                                        provenance_field: format!(
                                            "spec.{field_name}[{cname}].env.secretKeyRef"
                                        ),
                                    });
                                }
                            }
                        }
                    }
                }
            }

            if let Some(vols) = data.pointer("/spec/volumes").and_then(Value::as_array) {
                for v in vols {
                    if let Some(cm) = v.pointer("/configMap/name").and_then(Value::as_str) {
                        config_refs.push(ConfigRefTarget {
                            kind: "ConfigMap".into(),
                            name: cm.to_string(),
                            provenance_field: "spec.volumes[].configMap.name".into(),
                        });
                    }
                    if let Some(sec) = v.pointer("/secret/secretName").and_then(Value::as_str) {
                        config_refs.push(ConfigRefTarget {
                            kind: "Secret".into(),
                            name: sec.to_string(),
                            provenance_field: "spec.volumes[].secret.secretName".into(),
                        });
                    }
                    if let Some(pvc) = v
                        .pointer("/persistentVolumeClaim/claimName")
                        .and_then(Value::as_str)
                    {
                        config_refs.push(ConfigRefTarget {
                            kind: "PersistentVolumeClaim".into(),
                            name: pvc.to_string(),
                            provenance_field: "spec.volumes[].persistentVolumeClaim.claimName"
                                .into(),
                        });
                    }
                }
            }
            if let Some(sa) = str_at(data, &["spec", "serviceAccountName"]) {
                config_refs.push(ConfigRefTarget {
                    kind: "ServiceAccount".into(),
                    name: sa.to_string(),
                    provenance_field: "spec.serviceAccountName".into(),
                });
            }

            let mut total_restarts = 0i32;
            let mut ready_count = 0i32;
            let mut total_count = 0i32;
            let mut worst_reason: Option<String> = None;

            for (status_field, is_init) in [
                ("containerStatuses", false),
                ("initContainerStatuses", true),
            ] {
                if let Some(arr) = data
                    .pointer(&format!("/status/{status_field}"))
                    .and_then(Value::as_array)
                {
                    for cs in arr {
                        let cname = cs
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or("container")
                            .to_string();
                        let ready = cs.get("ready").and_then(Value::as_bool).unwrap_or(false);
                        let rc = cs.get("restartCount").and_then(Value::as_i64).unwrap_or(0) as i32;
                        let image = cs
                            .get("image")
                            .and_then(Value::as_str)
                            .map(String::from)
                            .or_else(|| spec_map.get(&cname).map(|m| m.image.clone()))
                            .unwrap_or_default();
                        let (state_str, reason) = extract_container_state(cs);
                        if !is_init {
                            total_count += 1;
                            if ready {
                                ready_count += 1;
                            }
                            total_restarts += rc;
                        }
                        if let Some(ref r) = reason
                            && is_failure_container_reason(r)
                        {
                            let labeled = if is_init {
                                format!("Init:{r}")
                            } else {
                                r.clone()
                            };
                            if worst_reason.is_none() || !is_init {
                                worst_reason = Some(labeled);
                            }
                        }
                        let meta = spec_map.get(&cname);
                        containers.push(ContainerSummary {
                            name: cname,
                            image,
                            ready,
                            state: state_str,
                            reason,
                            last_termination: extract_last_termination(cs),
                            restarts: rc,
                            is_init,
                            has_memory_limit: meta.is_some_and(|m| m.has_mem_lim),
                            has_cpu_request: meta.is_some_and(|m| m.has_cpu_req),
                            cpu_request: meta.and_then(|m| m.cpu_req.clone()),
                            cpu_limit: meta.and_then(|m| m.cpu_lim.clone()),
                            memory_request: meta.and_then(|m| m.mem_req.clone()),
                            memory_limit: meta.and_then(|m| m.mem_lim.clone()),
                        });
                    }
                }
            }

            if containers.is_empty() {
                for (cname, meta) in &spec_map {
                    if !meta.is_init {
                        total_count += 1;
                    }
                    containers.push(ContainerSummary {
                        name: cname.clone(),
                        image: meta.image.clone(),
                        ready: false,
                        state: phase.to_string(),
                        reason: None,
                        last_termination: None,
                        restarts: 0,
                        is_init: meta.is_init,
                        has_memory_limit: meta.has_mem_lim,
                        has_cpu_request: meta.has_cpu_req,
                        cpu_request: meta.cpu_req.clone(),
                        cpu_limit: meta.cpu_lim.clone(),
                        memory_request: meta.mem_req.clone(),
                        memory_limit: meta.mem_lim.clone(),
                    });
                }
            }

            restarts = Some(total_restarts);
            replicas_ready = Some(ready_count);
            replicas_desired = Some(total_count);
            summary_fields.insert("Ready".into(), format!("{ready_count}/{total_count}"));
            summary_fields.insert("Restarts".into(), total_restarts.to_string());

            if is_terminating {
                status_label = "Terminating".to_string();
                health = HealthStatus::Warning;
            } else if let Some(reason) = worst_reason {
                status_label = reason;
                health = HealthStatus::Danger;
            } else {
                status_label = phase.to_string();
                health = match phase {
                    "Running" if ready_count == total_count && total_count > 0 => {
                        HealthStatus::Healthy
                    }
                    "Running" => HealthStatus::Warning,
                    "Succeeded" => HealthStatus::Info,
                    "Pending" => HealthStatus::Warning,
                    "Failed" => HealthStatus::Danger,
                    _ => HealthStatus::Unknown,
                };
            }
        }
        "Node" => {
            gpu = Some(node_facts(data));
            let mut ready_status: Option<&str> = None;
            let mut pressure = Vec::new();
            if let Some(conds) = data.pointer("/status/conditions").and_then(Value::as_array) {
                for c in conds {
                    let ctype = c.get("type").and_then(Value::as_str).unwrap_or("");
                    let cstatus = c.get("status").and_then(Value::as_str).unwrap_or("");
                    if ctype == "Ready" {
                        ready_status = Some(cstatus);
                    } else if cstatus == "True"
                        && matches!(
                            ctype,
                            "MemoryPressure"
                                | "DiskPressure"
                                | "PIDPressure"
                                | "NetworkUnavailable"
                        )
                    {
                        pressure.push(ctype.to_string());
                    }
                }
            }
            let unschedulable = data
                .pointer("/spec/unschedulable")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            match ready_status {
                Some("True") => {
                    let mut parts = vec!["Ready"];
                    // First, because narrow columns cut off the end
                    parts.extend(pressure.iter().map(String::as_str));
                    if unschedulable {
                        parts.push("SchedulingDisabled");
                    }
                    status_label = parts.join(",");
                    health = if unschedulable || !pressure.is_empty() {
                        HealthStatus::Warning
                    } else {
                        HealthStatus::Healthy
                    };
                }
                Some(_) => {
                    status_label = "NotReady".to_string();
                    health = HealthStatus::Danger;
                }
                None => {
                    status_label = "Unknown".to_string();
                    health = HealthStatus::Unknown;
                }
            }

            let roles: Vec<String> = labels
                .keys()
                .filter_map(|k| k.strip_prefix("node-role.kubernetes.io/"))
                .filter(|r| !r.is_empty())
                .map(String::from)
                .collect();
            summary_fields.insert(
                "Roles".into(),
                if roles.is_empty() {
                    "worker".into()
                } else {
                    roles.join(", ")
                },
            );
            if let Some(ver) = str_at(data, &["status", "nodeInfo", "kubeletVersion"]) {
                summary_fields.insert("Version".into(), ver.to_string());
            }
            if let Some(os) = str_at(data, &["status", "nodeInfo", "osImage"]) {
                summary_fields.insert("OS".into(), os.to_string());
            }
            if let Some(cpu) = str_at(data, &["status", "capacity", "cpu"]) {
                summary_fields.insert("CPU Capacity".into(), format_k8s_cpu(cpu));
            }
            if let Some(cpu_alloc) = str_at(data, &["status", "allocatable", "cpu"]) {
                summary_fields.insert("CPU Allocatable".into(), format_k8s_cpu(cpu_alloc));
            }
            if let Some(mem) = str_at(data, &["status", "capacity", "memory"]) {
                summary_fields.insert("Memory Capacity".into(), format_k8s_memory(mem));
            }
            if let Some(mem_alloc) = str_at(data, &["status", "allocatable", "memory"]) {
                summary_fields.insert("Memory Allocatable".into(), format_k8s_memory(mem_alloc));
            }
            if let Some(pods_alloc) = str_at(data, &["status", "allocatable", "pods"])
                .or_else(|| str_at(data, &["status", "capacity", "pods"]))
            {
                summary_fields.insert("Pod Capacity".into(), pods_alloc.to_string());
            }
            if let Some(addrs) = data.pointer("/status/addresses").and_then(Value::as_array) {
                for a in addrs {
                    if a.get("type").and_then(Value::as_str) == Some("InternalIP")
                        && let Some(ip) = a.get("address").and_then(Value::as_str)
                    {
                        pod_ip = Some(ip.to_string());
                        break;
                    }
                }
            }
        }
        "Deployment" | "ReplicaSet" | "StatefulSet" => {
            gpu = Some(template_facts(data));
            let desired = i32_at(data, &["spec", "replicas"]).unwrap_or(1);
            let ready = i32_at(data, &["status", "readyReplicas"]).unwrap_or(0);
            // Kubernetes JSON uses omitempty for 0 values on Deployment status fields
            let available = if kind == "Deployment" {
                i32_at(data, &["status", "availableReplicas"]).unwrap_or(0)
            } else {
                i32_at(data, &["status", "availableReplicas"]).unwrap_or(ready)
            };
            let updated = if kind == "Deployment" {
                i32_at(data, &["status", "updatedReplicas"]).unwrap_or(0)
            } else {
                i32_at(data, &["status", "updatedReplicas"]).unwrap_or(ready)
            };
            let generation = obj.metadata.generation;
            let observed_generation = data
                .pointer("/status/observedGeneration")
                .and_then(Value::as_i64);

            replicas_desired = Some(desired);
            replicas_ready = Some(ready);
            replicas_available = Some(available);
            replicas_updated = Some(updated);
            summary_fields.insert("Replicas".into(), format!("{ready}/{desired}"));
            if kind == "Deployment" {
                summary_fields.insert("Available".into(), format!("{available}/{desired}"));
                summary_fields.insert("Updated".into(), format!("{updated}/{desired}"));
            }
            if let Some(strategy) = str_at(data, &["spec", "strategy", "type"])
                .or_else(|| str_at(data, &["spec", "updateStrategy", "type"]))
            {
                summary_fields.insert("Strategy".into(), strategy.to_string());
            }

            let mut replica_failure = false;
            let mut deadline_exceeded = false;
            let mut available_false = false;
            if let Some(conds) = data.pointer("/status/conditions").and_then(Value::as_array) {
                for c in conds {
                    let ctype = c.get("type").and_then(Value::as_str).unwrap_or("");
                    let cstatus = c.get("status").and_then(Value::as_str).unwrap_or("");
                    let creason = c.get("reason").and_then(Value::as_str).unwrap_or("");
                    if ctype == "ReplicaFailure" && cstatus == "True" {
                        replica_failure = true;
                    }
                    if ctype == "Progressing"
                        && cstatus == "False"
                        && creason == "ProgressDeadlineExceeded"
                    {
                        deadline_exceeded = true;
                    }
                    if ctype == "Available" && cstatus == "False" {
                        available_false = true;
                    }
                }
            }

            let gen_lag = match (generation, observed_generation) {
                (Some(g), Some(og)) => og < g,
                _ => false,
            };

            if desired == 0 {
                status_label = "Scaled to 0".to_string();
                health = HealthStatus::Info;
            } else if replica_failure || deadline_exceeded || (available_false && ready == 0) {
                status_label = if ready == 0 {
                    "Unavailable".to_string()
                } else {
                    "Degraded".to_string()
                };
                health = HealthStatus::Danger;
            } else if ready == 0 {
                status_label = "Unavailable".to_string();
                health = HealthStatus::Danger;
            } else if ready < desired
                || available < desired
                || updated < updates_wanted(data, desired)
                || gen_lag
            {
                status_label = "Progressing".to_string();
                health = HealthStatus::Warning;
            } else {
                status_label = "Healthy".to_string();
                health = HealthStatus::Healthy;
            }
        }
        "DaemonSet" => {
            let desired = i32_at(data, &["status", "desiredNumberScheduled"]).unwrap_or(0);
            let ready = i32_at(data, &["status", "numberReady"]).unwrap_or(0);
            let available = i32_at(data, &["status", "numberAvailable"]).unwrap_or(0);
            let updated = i32_at(data, &["status", "updatedNumberScheduled"]).unwrap_or(0);
            replicas_desired = Some(desired);
            replicas_ready = Some(ready);
            replicas_available = Some(available);
            replicas_updated = Some(updated);
            summary_fields.insert("Scheduled".into(), format!("{ready}/{desired}"));
            summary_fields.insert("Available".into(), format!("{available}/{desired}"));
            summary_fields.insert("Updated".into(), format!("{updated}/{desired}"));
            if desired == 0 {
                status_label = "0 scheduled".into();
                health = HealthStatus::Info;
            } else if ready >= desired
                && available >= desired
                && updated >= updates_wanted(data, desired)
            {
                status_label = "Healthy".into();
                health = HealthStatus::Healthy;
            } else if ready == 0 {
                status_label = "Unavailable".into();
                health = HealthStatus::Danger;
            } else {
                status_label = "Progressing".into();
                health = HealthStatus::Warning;
            }
        }
        "Job" => {
            let suspend = data
                .pointer("/spec/suspend")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let succeeded = i32_at(data, &["status", "succeeded"]).unwrap_or(0);
            let failed = i32_at(data, &["status", "failed"]).unwrap_or(0);
            let active = i32_at(data, &["status", "active"]).unwrap_or(0);
            let completions = i32_at(data, &["spec", "completions"]).unwrap_or(1);
            let mut cond_complete = false;
            let mut cond_failed = false;
            if let Some(conds) = data.pointer("/status/conditions").and_then(Value::as_array) {
                for c in conds {
                    let ct = c.get("type").and_then(Value::as_str).unwrap_or("");
                    let cs = c.get("status").and_then(Value::as_str).unwrap_or("");
                    if ct == "Complete" && cs == "True" {
                        cond_complete = true;
                    } else if ct == "Failed" && cs == "True" {
                        cond_failed = true;
                    }
                }
            }
            summary_fields.insert("Completions".into(), format!("{succeeded}/{completions}"));
            if active > 0 {
                summary_fields.insert("Active".into(), active.to_string());
            }
            if failed > 0 {
                summary_fields.insert("Failed".into(), failed.to_string());
            }
            status_label = if suspend {
                "Suspended".into()
            } else if cond_failed {
                "Failed".into()
            } else if cond_complete || succeeded >= completions {
                "Complete".into()
            } else if active > 0 {
                "Running".into()
            } else if failed > 0 {
                "Retrying".into()
            } else {
                "Pending".into()
            };
            health = match status_label.as_str() {
                "Complete" => HealthStatus::Healthy,
                "Failed" => HealthStatus::Danger,
                "Suspended" | "Pending" | "Retrying" => HealthStatus::Warning,
                _ => HealthStatus::Info,
            };
        }
        "CronJob" => {
            let schedule = str_at(data, &["spec", "schedule"]).unwrap_or("-");
            let suspend = data
                .pointer("/spec/suspend")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let active_count = data
                .pointer("/status/active")
                .and_then(Value::as_array)
                .map(|a| a.len())
                .unwrap_or(0);
            summary_fields.insert("Schedule".into(), schedule.to_string());
            summary_fields.insert(
                "Suspended".into(),
                if suspend { "Yes" } else { "No" }.into(),
            );
            summary_fields.insert("Active Jobs".into(), active_count.to_string());
            if let Some(last) = str_at(data, &["status", "lastScheduleTime"]) {
                summary_fields.insert("Last Schedule".into(), last.to_string());
            }
            status_label = if suspend {
                "Suspended".into()
            } else {
                "Scheduled".into()
            };
            health = if suspend {
                HealthStatus::Warning
            } else {
                HealthStatus::Healthy
            };
        }
        "Service" => {
            let svc_type = str_at(data, &["spec", "type"]).unwrap_or("ClusterIP");
            let cluster_ip = str_at(data, &["spec", "clusterIP"]).unwrap_or("-");
            summary_fields.insert("Type".into(), svc_type.to_string());
            summary_fields.insert("Cluster IP".into(), cluster_ip.to_string());
            if let Some(ports) = data.pointer("/spec/ports").and_then(Value::as_array) {
                let p_str: Vec<String> = ports
                    .iter()
                    .filter_map(|p| {
                        let port = p.get("port")?.as_i64()?;
                        let proto = p.get("protocol").and_then(Value::as_str).unwrap_or("TCP");
                        Some(format!("{port}/{proto}"))
                    })
                    .collect();
                if !p_str.is_empty() {
                    summary_fields.insert("Ports".into(), p_str.join(", "));
                }
            }
            if let Some(ing) = data
                .pointer("/status/loadBalancer/ingress")
                .and_then(Value::as_array)
            {
                let ext: Vec<String> = ing
                    .iter()
                    .filter_map(|e| {
                        e.get("ip")
                            .or_else(|| e.get("hostname"))
                            .and_then(Value::as_str)
                            .map(String::from)
                    })
                    .collect();
                if !ext.is_empty() {
                    summary_fields.insert("External IP".into(), ext.join(", "));
                }
            }
            if let Some(sel) = data.pointer("/spec/selector").and_then(Value::as_object) {
                for (k, v) in sel {
                    if let Some(sv) = v.as_str() {
                        selector.insert(k.clone(), sv.to_string());
                    }
                }
            }
            status_label = svc_type.to_string();
            health = HealthStatus::Info;
        }
        "Ingress" => {
            let mut hosts = Vec::new();
            if let Some(rules) = data.pointer("/spec/rules").and_then(Value::as_array) {
                for rule in rules {
                    if let Some(h) = rule.get("host").and_then(Value::as_str) {
                        hosts.push(h.to_string());
                    }
                    if let Some(paths) = rule.pointer("/http/paths").and_then(Value::as_array) {
                        for p in paths {
                            if let Some(svc) =
                                p.pointer("/backend/service/name").and_then(Value::as_str)
                            {
                                ingress_backends.push(svc.to_string());
                            }
                        }
                    }
                }
            }
            if let Some(def_svc) = str_at(data, &["spec", "defaultBackend", "service", "name"]) {
                ingress_backends.push(def_svc.to_string());
            }
            summary_fields.insert(
                "Hosts".into(),
                if hosts.is_empty() {
                    "*".into()
                } else {
                    hosts.join(", ")
                },
            );
            if let Some(class) = str_at(data, &["spec", "ingressClassName"]) {
                summary_fields.insert("Class".into(), class.to_string());
            }
            let has_addr = data
                .pointer("/status/loadBalancer/ingress")
                .and_then(Value::as_array)
                .is_some_and(|a| !a.is_empty());
            if let Some(addrs) = data
                .pointer("/status/loadBalancer/ingress")
                .and_then(Value::as_array)
            {
                let ext: Vec<String> = addrs
                    .iter()
                    .filter_map(|e| {
                        e.get("ip")
                            .or_else(|| e.get("hostname"))
                            .and_then(Value::as_str)
                            .map(String::from)
                    })
                    .collect();
                if !ext.is_empty() {
                    summary_fields.insert("Address".into(), ext.join(", "));
                }
            }
            status_label = if has_addr {
                "Routed".into()
            } else {
                "Configured".into()
            };
            health = if has_addr {
                HealthStatus::Healthy
            } else {
                HealthStatus::Info
            };
        }
        "NetworkPolicy" => {
            let ptypes: Vec<String> = data
                .pointer("/spec/policyTypes")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(String::from)
                        .collect()
                })
                .unwrap_or_default();
            let types_str = if ptypes.is_empty() {
                "Ingress".to_string()
            } else {
                ptypes.join(", ")
            };
            summary_fields.insert("Policy Types".into(), types_str.clone());
            let sel_str = data
                .pointer("/spec/podSelector/matchLabels")
                .and_then(Value::as_object)
                .filter(|m| !m.is_empty())
                .map(|m| {
                    m.iter()
                        .filter_map(|(k, v)| v.as_str().map(|sv| format!("{k}={sv}")))
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .unwrap_or_else(|| "All pods".to_string());
            summary_fields.insert("Pod Selector".into(), sel_str);
            status_label = types_str;
            health = HealthStatus::Info;
        }
        "ConfigMap" => {
            let key_count = data
                .get("data")
                .and_then(Value::as_object)
                .map(|m| m.len())
                .unwrap_or(0)
                + data
                    .get("binaryData")
                    .and_then(Value::as_object)
                    .map(|m| m.len())
                    .unwrap_or(0);
            summary_fields.insert("Keys".into(), key_count.to_string());
            status_label = if key_count == 1 {
                "1 key".to_string()
            } else {
                format!("{key_count} keys")
            };
            health = HealthStatus::Info;
        }
        "Secret" => {
            let stype = data.get("type").and_then(Value::as_str).unwrap_or("Opaque");
            let key_count = data
                .get("data")
                .and_then(Value::as_object)
                .map(|m| m.len())
                .unwrap_or(0);
            summary_fields.insert("Type".into(), stype.to_string());
            summary_fields.insert("Keys".into(), format!("{key_count} (masked)"));
            status_label = stype.to_string();
            health = HealthStatus::Info;
        }
        "PersistentVolumeClaim" => {
            let phase = str_at(data, &["status", "phase"]).unwrap_or("Pending");
            status_label = phase.to_string();
            health = match phase {
                "Bound" => HealthStatus::Healthy,
                "Pending" => HealthStatus::Warning,
                _ => HealthStatus::Danger,
            };
            if let Some(cap) = str_at(data, &["status", "capacity", "storage"])
                .or_else(|| str_at(data, &["spec", "resources", "requests", "storage"]))
            {
                summary_fields.insert("Capacity".into(), format_k8s_memory(cap));
            }
            if let Some(sc) = str_at(data, &["spec", "storageClassName"]) {
                summary_fields.insert("StorageClass".into(), sc.to_string());
            }
            if let Some(vol) = str_at(data, &["spec", "volumeName"]) {
                summary_fields.insert("Volume".into(), vol.to_string());
            }
        }
        "PersistentVolume" => {
            let phase = str_at(data, &["status", "phase"]).unwrap_or("Available");
            status_label = phase.to_string();
            health = match phase {
                "Bound" | "Available" => HealthStatus::Healthy,
                "Released" => HealthStatus::Warning,
                _ => HealthStatus::Danger,
            };
            if let Some(cap) = str_at(data, &["spec", "capacity", "storage"]) {
                summary_fields.insert("Capacity".into(), format_k8s_memory(cap));
            }
            if let Some(sc) = str_at(data, &["spec", "storageClassName"]) {
                summary_fields.insert("StorageClass".into(), sc.to_string());
            }
        }
        "StorageClass" => {
            let provisioner = data
                .get("provisioner")
                .and_then(Value::as_str)
                .unwrap_or("-");
            let reclaim = data
                .get("reclaimPolicy")
                .and_then(Value::as_str)
                .unwrap_or("Delete");
            let binding = data
                .get("volumeBindingMode")
                .and_then(Value::as_str)
                .unwrap_or("Immediate");
            let is_default = annotations
                .get("storageclass.kubernetes.io/is-default-class")
                .is_some_and(|v| v == "true");
            summary_fields.insert("Provisioner".into(), provisioner.to_string());
            summary_fields.insert("Reclaim Policy".into(), reclaim.to_string());
            summary_fields.insert("Binding Mode".into(), binding.to_string());
            if is_default {
                summary_fields.insert("Default".into(), "Yes".into());
            }
            status_label = if is_default {
                "Default".into()
            } else {
                reclaim.to_string()
            };
            health = HealthStatus::Info;
        }
        "ServiceAccount" => {
            let secrets_count = data
                .get("secrets")
                .and_then(Value::as_array)
                .map(|a| a.len())
                .unwrap_or(0);
            let pull_secrets_count = data
                .get("imagePullSecrets")
                .and_then(Value::as_array)
                .map(|a| a.len())
                .unwrap_or(0);
            summary_fields.insert("Secrets".into(), secrets_count.to_string());
            summary_fields.insert("Image Pull Secrets".into(), pull_secrets_count.to_string());
            status_label = "Configured".into();
            health = HealthStatus::Info;
        }
        "Role" | "ClusterRole" => {
            let rule_count = data
                .get("rules")
                .and_then(Value::as_array)
                .map(|a| a.len())
                .unwrap_or(0);
            summary_fields.insert("Rules".into(), rule_count.to_string());
            status_label = if rule_count == 1 {
                "1 rule".to_string()
            } else {
                format!("{rule_count} rules")
            };
            health = HealthStatus::Info;
        }
        "RoleBinding" | "ClusterRoleBinding" => {
            let role_kind = str_at(data, &["roleRef", "kind"]).unwrap_or("Role");
            let role_name = str_at(data, &["roleRef", "name"]).unwrap_or("-");
            let subj_count = data
                .get("subjects")
                .and_then(Value::as_array)
                .map(|a| a.len())
                .unwrap_or(0);
            summary_fields.insert("Role".into(), format!("{role_kind}/{role_name}"));
            summary_fields.insert("Subjects".into(), subj_count.to_string());
            status_label = if subj_count == 1 {
                "1 subject".to_string()
            } else {
                format!("{subj_count} subjects")
            };
            health = HealthStatus::Info;
        }
        "Namespace" => {
            let phase = str_at(data, &["status", "phase"]).unwrap_or("Active");
            status_label = phase.to_string();
            health = if phase == "Active" {
                HealthStatus::Healthy
            } else {
                HealthStatus::Warning
            };
        }
        "CustomResourceDefinition" => {
            if let Some(group) = str_at(data, &["spec", "group"]) {
                summary_fields.insert("Group".into(), group.to_string());
            }
            if let Some(scope) = str_at(data, &["spec", "scope"]) {
                summary_fields.insert("Scope".into(), scope.to_string());
            }
            if let Some(vers) = data.pointer("/spec/versions").and_then(Value::as_array) {
                let names: Vec<String> = vers
                    .iter()
                    .filter(|v| v.get("served").and_then(Value::as_bool).unwrap_or(true))
                    .filter_map(|v| v.get("name").and_then(Value::as_str).map(String::from))
                    .collect();
                if !names.is_empty() {
                    summary_fields.insert("Versions".into(), names.join(", "));
                }
            }
            let established = data
                .pointer("/status/conditions")
                .and_then(Value::as_array)
                .is_some_and(|arr| {
                    arr.iter().any(|c| {
                        c.get("type").and_then(Value::as_str) == Some("Established")
                            && c.get("status").and_then(Value::as_str) == Some("True")
                    })
                });
            status_label = if established {
                "Established".into()
            } else {
                "Pending".into()
            };
            health = if established {
                HealthStatus::Healthy
            } else {
                HealthStatus::Warning
            };
        }
        "ClusterQueue" | "LocalQueue" | "Workload"
            if api_version.starts_with("kueue.x-k8s.io/") =>
        {
            let (label, state_health, facts) = match kind.as_str() {
                "ClusterQueue" => cluster_queue(data),
                "Workload" => workload(data),
                _ => local_queue(data),
            };
            (status_label, health, gpu) = (label.to_string(), state_health, facts);
        }
        _ if api_version.starts_with("resource.k8s.io/") => {
            (status_label, health, gpu) = device_object(&kind, data);
        }
        "ScaledObject" if api_version.starts_with("keda.sh/") => {
            let facts = scaler_facts(data, &annotations);
            let (label, state_health) = scaler_status(facts.state);
            (status_label, health) = (label.to_string(), state_health);
            gpu = Some(GpuFacts::Scaler(facts));
        }
        _ => {
            // For CRDs and unmapped kinds, derive status truthfully from status fields/conditions;
            // never fabricate "Active" when no status exists.
            if api_version.starts_with("serving.kserve.io/")
                || (api_version.starts_with("apps.nvidia.com/") && kind == "NIMService")
            {
                gpu = Some(service_facts(data));
            }
            if api_version.starts_with("gateway.networking.k8s.io/") {
                ingress_backends = route_backends(data, namespace.as_deref());
            }
            if let Some(phase) = str_at(data, &["status", "phase"]) {
                status_label = phase.to_string();
            } else if matches!(gpu, Some(GpuFacts::Service { .. }))
                && condition(data, "Stopped").and_then(|c| c.get("status")?.as_str())
                    == Some("True")
            {
                // Stopped on purpose, so its "Ready" condition is not a failure
                status_label = "Stopped".to_string();
            } else if let Some(state) = str_at(data, &["status", "state"]) {
                status_label = state.to_string();
            } else if let Some(sync) = str_at(data, &["status", "sync", "status"]) {
                status_label = sync.to_string();
            } else if let Some((cond_label, cond_ok)) = extract_primary_condition(data) {
                status_label = if cond_ok {
                    cond_label
                } else {
                    format!("Not {cond_label}")
                };
            } else {
                status_label = "Observed".to_string();
            }
            health = match status_label.as_str() {
                // KubeRay writes its states in lower case
                "Ready" | "ready" | "Healthy" | "Synced" | "Bound" | "Running" | "Established"
                | "Available" => HealthStatus::Healthy,
                "Degraded" | "Failed" | "failed" | "Error" | "Not Ready" | "NotReady"
                | "Not Available" => HealthStatus::Danger,
                "Progressing" | "Pending" | "OutOfSync" => HealthStatus::Warning,
                _ => HealthStatus::Info,
            };

            // Extract concise scalar fallback fields from status/spec when printer columns are absent
            for (label, path) in [
                ("Chart", &["spec", "chart"][..]),
                ("Version", &["spec", "version"][..]),
                ("Target Namespace", &["spec", "targetNamespace"][..]),
                ("Source", &["spec", "source"][..]),
                ("Sync", &["status", "sync", "status"][..]),
                ("Health", &["status", "health", "status"][..]),
                ("Job", &["status", "jobName"][..]),
                ("Endpoint", &["spec", "endpoint"][..]),
                ("Host", &["spec", "host"][..]),
                ("Issuer", &["spec", "issuerRef", "name"][..]),
            ] {
                if summary_fields.len() >= 4 {
                    break;
                }
                if let Some(val) = scalar_at(data, path) {
                    summary_fields.insert(label.into(), val);
                }
            }
        }
    }

    let ready_since = data
        .pointer("/status/conditions")
        .and_then(Value::as_array)
        .filter(|_| kind == "Pod")
        .and_then(|conditions| {
            conditions.iter().find(|c| {
                c.get("type").and_then(Value::as_str) == Some("Ready")
                    && c.get("status").and_then(Value::as_str) == Some("True")
            })
        })
        .and_then(|c| DateTime::parse_from_rfc3339(c.get("lastTransitionTime")?.as_str()?).ok())
        .map(|t| t.to_utc());

    let relations = crate::relations::relations(&api_version, &kind, obj);
    ResourceSummary {
        resource_ref: ResourceRef {
            context_id: context_id.clone(),
            api_version,
            kind,
            plural: plural.to_string(),
            namespace,
            name,
            uid,
            resource_version,
        },
        status_label,
        health,
        created_at,
        ready_since,
        age_seconds,
        labels,
        annotations,
        owner_refs,
        summary_fields,
        replicas_desired,
        replicas_ready,
        replicas_available,
        replicas_updated,
        restarts,
        node_name,
        pod_ip,
        containers,
        selector,
        config_refs,
        ingress_backends,
        relations,
        gpu,
    }
}

/// The Services that the rules of a route of the Gateway API name.
fn route_backends(data: &Value, own_namespace: Option<&str>) -> Vec<String> {
    let list = |value: &Value, key: &str| value[key].as_array().cloned().unwrap_or_default();
    list(&data["spec"], "rules")
        .iter()
        .flat_map(|rule| list(rule, "backendRefs"))
        .filter(|backend| backend["kind"].as_str().unwrap_or("Service") == "Service")
        .filter_map(|backend| {
            let name = backend["name"].as_str()?;
            Some(match backend["namespace"].as_str() {
                Some(other) if Some(other) != own_namespace => format!("{other}/{name}"),
                _ => name.to_string(),
            })
        })
        .collect()
}

pub fn build_resource_detail(
    context_id: &ContextId,
    api_version_hint: &str,
    kind_hint: &str,
    plural: &str,
    obj: &DynamicObject,
    events: Vec<EventSummary>,
) -> ResourceDetail {
    let summary = project_dynamic_object(context_id, api_version_hint, kind_hint, plural, obj);
    let is_secret = summary.resource_ref.kind == "Secret";

    let mut yaml_obj = serde_json::to_value(obj).unwrap_or(Value::Null);
    if let Some(root) = yaml_obj.as_object_mut() {
        let missing_av = root
            .get("apiVersion")
            .and_then(Value::as_str)
            .is_none_or(|s| s.is_empty());
        if missing_av {
            root.insert(
                "apiVersion".to_string(),
                Value::String(summary.resource_ref.api_version.clone()),
            );
        }
        let missing_kind = root
            .get("kind")
            .and_then(Value::as_str)
            .is_none_or(|s| s.is_empty() || s == "Unknown");
        if missing_kind {
            root.insert(
                "kind".to_string(),
                Value::String(summary.resource_ref.kind.clone()),
            );
        }
    }

    if let Some(meta) = yaml_obj.get_mut("metadata").and_then(Value::as_object_mut) {
        meta.remove("managedFields");
        if is_secret && meta.contains_key("annotations") {
            meta.insert("annotations".to_string(), json!(summary.annotations));
        }
    }

    let mut secret_keys = None;
    let mut config_data = None;

    if is_secret {
        let mut keys = Vec::new();
        for field in ["data", "stringData"] {
            if let Some(data_map) = yaml_obj.get_mut(field).and_then(Value::as_object_mut) {
                for (k, v) in data_map.iter_mut() {
                    let len = v.as_str().map(|s| s.len()).unwrap_or(0);
                    keys.push(MaskedSecretKey {
                        key: k.clone(),
                        byte_length: len,
                        masked: true,
                    });
                    *v = Value::String("<MASKED - use Reveal action to view>".to_string());
                }
            }
        }
        secret_keys = Some(keys);
    } else if summary.resource_ref.kind == "ConfigMap" {
        let mut cfg = BTreeMap::new();
        if let Some(data_map) = obj.data.get("data").and_then(Value::as_object) {
            for (k, v) in data_map {
                cfg.insert(k.clone(), v.as_str().unwrap_or("").to_string());
            }
        }
        config_data = Some(cfg);
    }

    let yaml = serde_yaml_ng::to_string(&yaml_obj).unwrap_or_else(|_| "# YAML render error".into());
    let conditions = extract_conditions(&obj.data);
    let metrics_note = metrics_note_for_kind(&summary.resource_ref.kind).to_string();

    ResourceDetail {
        gitops_owner: summary.gitops_owner(),
        summary,
        yaml,
        conditions,
        events,
        events_error: None,
        secret_keys,
        config_data,
        metrics_note,
        uses_gpu: false,
    }
}

fn metrics_note_for_kind(kind: &str) -> &'static str {
    match kind {
        "Node" => {
            "Live CPU and memory usage is not shown because this app does not read it. Check node capacity and allocatable above, and Conditions below."
        }
        "Pod" => {
            "Live CPU and memory usage is not shown because this app does not read it. Check container spec requests/limits below."
        }
        "Deployment" | "StatefulSet" | "DaemonSet" | "ReplicaSet" => {
            "Live CPU and memory usage is not shown because this app does not read it. Check pod templates in YAML or individual Pods."
        }
        _ => "",
    }
}

fn is_failure_container_reason(reason: &str) -> bool {
    matches!(
        reason,
        "CrashLoopBackOff"
            | "OOMKilled"
            | "ImagePullBackOff"
            | "ErrImagePull"
            | "CreateContainerConfigError"
            | "CreateContainerError"
            | "InvalidImageName"
            | "RunContainerError"
            | "StartError"
            | "Error"
    )
}

fn extract_primary_condition(data: &Value) -> Option<(String, bool)> {
    let conds = data.pointer("/status/conditions")?.as_array()?;
    for preferred in ["Ready", "Available", "Synced", "Established"] {
        if let Some(c) = conds
            .iter()
            .find(|c| c.get("type").and_then(Value::as_str) == Some(preferred))
        {
            let ok = c.get("status").and_then(Value::as_str) == Some("True");
            return Some((preferred.to_string(), ok));
        }
    }
    None
}

fn scalar_at(data: &Value, path: &[&str]) -> Option<String> {
    let mut cur = data;
    for seg in path {
        cur = cur.get(*seg)?;
    }
    match cur {
        Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_string()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(if *b { "true" } else { "false" }.to_string()),
        _ => None,
    }
}

/// Evaluates common Kubernetes CRD `additionalPrinterColumns` JSONPath expressions against a
/// DynamicObject (e.g. `.spec.chart`, `.status.sync.status`, `.status.conditions[?(@.type=="Ready")].status`)
/// and populates `summary.summary_fields`.
pub fn apply_printer_columns(
    summary: &mut ResourceSummary,
    obj: &DynamicObject,
    columns: &[wackops_domain::PrinterColumnSpec],
) {
    if columns.is_empty() {
        return;
    }
    let root = serde_json::to_value(obj).unwrap_or(Value::Null);
    let mut populated = BTreeMap::new();
    for col in columns.iter().filter(|c| c.priority == 0).take(6) {
        if col.name.eq_ignore_ascii_case("age")
            || col.json_path.trim() == ".metadata.creationTimestamp"
        {
            continue;
        }
        if let Some(val) = eval_simple_jsonpath(&root, &col.json_path) {
            populated.insert(col.name.clone(), val);
        }
    }
    if !populated.is_empty() {
        summary.summary_fields = populated;
    }
}

fn eval_simple_jsonpath(root: &Value, raw_path: &str) -> Option<String> {
    let path = raw_path.trim().trim_start_matches('$').trim_start_matches('.');
    if path.is_empty() {
        return None;
    }
    let mut cur = root;
    // Handle `.status.conditions[?(@.type=="Ready")].status` pattern cleanly
    if let Some((prefix, rest)) = path.split_once("[?(@.") {
        for seg in prefix.split('.').filter(|s| !s.is_empty()) {
            cur = cur.get(seg)?;
        }
        let (cond_expr, tail) = rest.split_once(")]")?;
        let (field_name, expected_raw) = cond_expr.split_once("==")?;
        let expected = expected_raw
            .trim()
            .trim_matches('"')
            .trim_matches('\'');
        let arr = cur.as_array()?;
        cur = arr.iter().find(|item| {
            item.get(field_name.trim())
                .and_then(Value::as_str)
                .is_some_and(|v| v == expected)
        })?;
        for seg in tail.trim_start_matches('.').split('.').filter(|s| !s.is_empty()) {
            cur = cur.get(seg)?;
        }
    } else {
        for seg in path.split('.').filter(|s| !s.is_empty()) {
            if let Some((key, idx_part)) = seg.split_once('[') {
                if !key.is_empty() {
                    cur = cur.get(key)?;
                }
                let idx_str = idx_part.trim_end_matches(']');
                if let Ok(idx) = idx_str.parse::<usize>() {
                    cur = cur.get(idx)?;
                } else {
                    return None;
                }
            } else {
                cur = cur.get(seg)?;
            }
        }
    }
    match cur {
        Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_string()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(if *b { "true" } else { "false" }.to_string()),
        Value::Array(arr) => {
            let items: Vec<String> = arr
                .iter()
                .filter_map(|v| match v {
                    Value::String(s) => Some(s.clone()),
                    Value::Number(n) => Some(n.to_string()),
                    Value::Bool(b) => Some(b.to_string()),
                    _ => None,
                })
                .take(4)
                .collect();
            (!items.is_empty()).then(|| items.join(", "))
        }
        _ => None,
    }
}

pub fn format_k8s_cpu(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(milli) = trimmed.strip_suffix('m')
        && let Ok(val) = milli.parse::<f64>()
    {
        let cores = val / 1000.0;
        if (cores - cores.round()).abs() < 0.005 {
            let n = cores.round() as i64;
            return if n == 1 {
                "1 core".to_string()
            } else {
                format!("{n} cores")
            };
        }
        return format!("{cores:.2} cores ({trimmed})");
    }
    if let Ok(val) = trimmed.parse::<f64>() {
        if (val - val.round()).abs() < 0.005 {
            let n = val.round() as i64;
            return if n == 1 {
                "1 core".to_string()
            } else {
                format!("{n} cores")
            };
        }
        return format!("{val:.2} cores");
    }
    trimmed.to_string()
}

pub fn format_k8s_memory(raw: &str) -> String {
    let trimmed = raw.trim();
    let binary_units: &[(&str, f64)] = &[
        ("Ki", 1024.0),
        ("Mi", 1024.0 * 1024.0),
        ("Gi", 1024.0 * 1024.0 * 1024.0),
        ("Ti", 1024.0 * 1024.0 * 1024.0 * 1024.0),
    ];
    for (suffix, mult) in binary_units {
        if let Some(num) = trimmed.strip_suffix(suffix)
            && let Ok(v) = num.parse::<f64>()
        {
            return format_bytes_binary(v * mult);
        }
    }
    let decimal_units: &[(&str, f64)] = &[
        ("K", 1_000.0),
        ("k", 1_000.0),
        ("M", 1_000_000.0),
        ("G", 1_000_000_000.0),
        ("T", 1_000_000_000_000.0),
    ];
    for (suffix, mult) in decimal_units {
        if let Some(num) = trimmed.strip_suffix(suffix)
            && let Ok(v) = num.parse::<f64>()
        {
            return format_bytes_binary(v * mult);
        }
    }
    if let Ok(bytes) = trimmed.parse::<f64>() {
        return format_bytes_binary(bytes);
    }
    trimmed.to_string()
}

fn format_bytes_binary(bytes: f64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = KIB * 1024.0;
    const GIB: f64 = MIB * 1024.0;
    const TIB: f64 = GIB * 1024.0;

    if bytes >= TIB {
        format!("{:.1} TiB", bytes / TIB)
    } else if bytes >= GIB {
        format!("{:.1} GiB", bytes / GIB)
    } else if bytes >= MIB {
        format!("{:.0} MiB", bytes / MIB)
    } else if bytes >= KIB {
        format!("{:.0} KiB", bytes / KIB)
    } else {
        format!("{bytes:.0} B")
    }
}

fn extract_conditions(data: &Value) -> Vec<ConditionSummary> {
    data.pointer("/status/conditions")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .map(|c| ConditionSummary {
                    condition_type: c
                        .get("type")
                        .and_then(Value::as_str)
                        .unwrap_or("Unknown")
                        .to_string(),
                    status: c
                        .get("status")
                        .and_then(Value::as_str)
                        .unwrap_or("Unknown")
                        .to_string(),
                    reason: c.get("reason").and_then(Value::as_str).map(String::from),
                    message: c.get("message").and_then(Value::as_str).map(String::from),
                    last_transition_time: c
                        .get("lastTransitionTime")
                        .and_then(Value::as_str)
                        .map(String::from),
                })
                .collect()
        })
        .unwrap_or_default()
}

fn extract_container_state(cs: &Value) -> (String, Option<String>) {
    if let Some(waiting) = cs.pointer("/state/waiting") {
        let reason = waiting
            .get("reason")
            .and_then(Value::as_str)
            .map(String::from);
        return ("Waiting".to_string(), reason);
    }
    if let Some(term) = cs.pointer("/state/terminated") {
        let reason = term.get("reason").and_then(Value::as_str).map(String::from);
        return ("Terminated".to_string(), reason);
    }
    if cs.pointer("/state/running").is_some() {
        // A currently running container is active; do not permanently classify a healthy Running pod
        // as OOMKilled/Failed solely from historical lastState.terminated.
        return ("Running".to_string(), None);
    }
    ("Unknown".to_string(), None)
}

fn extract_last_termination(cs: &Value) -> Option<ContainerTermination> {
    let last = cs.pointer("/lastState/terminated")?;
    let text = |field| last.get(field).and_then(Value::as_str).map(String::from);
    Some(ContainerTermination {
        reason: text("reason"),
        exit_code: last.get("exitCode").and_then(Value::as_i64),
        finished_at: text("finishedAt"),
    })
}

pub(crate) fn str_at<'a>(val: &'a Value, path: &[&str]) -> Option<&'a str> {
    let mut curr = val;
    for p in path {
        curr = curr.get(*p)?;
    }
    curr.as_str()
}

/// How many Pods get the newest template without somebody's help.
fn updates_wanted(workload: &Value, desired: i32) -> i32 {
    if str_at(workload, &["spec", "updateStrategy", "type"]) == Some("OnDelete") {
        return 0;
    }
    let partition = &["spec", "updateStrategy", "rollingUpdate", "partition"];
    desired - i32_at(workload, partition).unwrap_or(0)
}

fn i32_at(val: &Value, path: &[&str]) -> Option<i32> {
    let mut curr = val;
    for p in path {
        curr = curr.get(*p)?;
    }
    curr.as_i64().map(|n| n as i32)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dyn_obj_without_types(val: Value) -> DynamicObject {
        let obj: DynamicObject = serde_json::from_value(val).expect("valid DynamicObject");
        assert!(
            obj.types.is_none(),
            "test fixture must mirror Kubernetes List item with omitted apiVersion/kind"
        );
        obj
    }

    #[test]
    fn reads_what_routes_lead_to() {
        let project = |api_version: &str, kind: &str, spec: Value| {
            let object = dyn_obj_without_types(json!({
                "metadata": { "name": "a", "namespace": "shop", "uid": "a" }, "spec": spec
            }));
            project_dynamic_object(&ContextId::new("live"), api_version, kind, "", &object)
        };
        let route = project(
            "gateway.networking.k8s.io/v1",
            "HTTPRoute",
            json!({ "rules": [
                { "backendRefs": [{ "name": "web" }, { "name": "api", "namespace": "shop" }] },
                { "backendRefs": [
                    { "name": "chat", "namespace": "ai" },
                    { "name": "files", "kind": "Bucket", "group": "example.com" }
                ] },
                {}
            ] }),
        );
        assert_eq!(route.ingress_backends, ["web", "api", "ai/chat"]);
    }

    #[test]
    fn a_cordoned_node_still_shows_its_pressure() {
        let label = |pressure: &str| {
            let node = dyn_obj_without_types(json!({
                "metadata": { "name": "node-1", "uid": "node-1" },
                "spec": { "unschedulable": true },
                "status": { "conditions": [
                    { "type": "DiskPressure", "status": pressure },
                    { "type": "Ready", "status": "True" }
                ] }
            }));
            project_dynamic_object(&ContextId::new("live"), "v1", "Node", "nodes", &node)
                .status_label
        };
        assert_eq!(label("False"), "Ready,SchedulingDisabled");
        assert_eq!(label("True"), "Ready,DiskPressure,SchedulingDisabled");
    }

    #[test]
    fn projects_live_node_list_item_without_types_accurately() {
        let obj = dyn_obj_without_types(json!({
            "metadata": {
                "name": "node-cp-1",
                "uid": "uid-node-cp-1",
                "resourceVersion": "99",
                "labels": {
                    "node-role.kubernetes.io/control-plane": "true",
                    "node-role.kubernetes.io/etcd": "true"
                }
            },
            "status": {
                "conditions": [
                    { "type": "Ready", "status": "True" },
                    { "type": "EtcdIsVoter", "status": "True" },
                    { "type": "MemoryPressure", "status": "False" }
                ],
                "addresses": [
                    { "type": "InternalIP", "address": "10.0.0.10" }
                ],
                "capacity": {
                    "cpu": "4",
                    "memory": "11613660Ki"
                },
                "nodeInfo": {
                    "kubeletVersion": "v1.37.4+rke2r1",
                    "osImage": "Ubuntu 24.04"
                }
            }
        }));

        let sum = project_dynamic_object(&ContextId::new("live"), "v1", "Node", "nodes", &obj);
        assert_eq!(sum.resource_ref.kind, "Node");
        assert_eq!(sum.resource_ref.api_version, "v1");
        assert_eq!(sum.status_label, "Ready");
        assert_eq!(sum.health, HealthStatus::Healthy);
        assert_eq!(
            sum.summary_fields.get("Roles").map(String::as_str),
            Some("control-plane, etcd")
        );
        assert_eq!(
            sum.summary_fields.get("Version").map(String::as_str),
            Some("v1.37.4+rke2r1")
        );
        assert_eq!(sum.pod_ip.as_deref(), Some("10.0.0.10"));
        assert_eq!(
            sum.summary_fields.get("CPU Capacity").map(String::as_str),
            Some("4 cores")
        );
        assert_eq!(
            sum.summary_fields.get("Memory Capacity").map(String::as_str),
            Some("11.1 GiB")
        );
        // Must not duplicate Internal IP in summary_fields
        assert!(!sum.summary_fields.contains_key("Internal IP"));
    }

    #[test]
    fn projects_live_pod_running_succeeded_and_crashloop_without_types() {
        let running = dyn_obj_without_types(json!({
            "metadata": { "name": "litellm-abc", "namespace": "ai-gateway", "uid": "u1" },
            "spec": {
                "nodeName": "node-cp-1",
                "containers": [{ "name": "litellm", "image": "ghcr.io/berriai/litellm:v1" }]
            },
            "status": {
                "phase": "Running",
                "podIP": "10.42.0.5",
                "containerStatuses": [{
                    "name": "litellm",
                    "ready": true,
                    "restartCount": 2,
                    "state": { "running": { "startedAt": "2026-01-01T00:00:00Z" } }
                }]
            }
        }));
        let p_run = project_dynamic_object(&ContextId::new("live"), "v1", "Pod", "pods", &running);
        assert_eq!(p_run.resource_ref.kind, "Pod");
        assert_eq!(p_run.status_label, "Running");
        assert_eq!(p_run.health, HealthStatus::Healthy);
        assert_eq!(p_run.node_name.as_deref(), Some("node-cp-1"));
        assert_eq!(p_run.restarts, Some(2));
        assert_eq!(
            p_run.summary_fields.get("Ready").map(String::as_str),
            Some("1/1")
        );
        assert!(!p_run.summary_fields.contains_key("Node"));

        let succeeded = dyn_obj_without_types(json!({
            "metadata": { "name": "sync-job-1", "namespace": "ai-serving", "uid": "u2" },
            "spec": { "nodeName": "edge", "containers": [{ "name": "job", "image": "busybox:1.36" }] },
            "status": {
                "phase": "Succeeded",
                "containerStatuses": [{
                    "name": "job",
                    "ready": false,
                    "restartCount": 0,
                    "state": { "terminated": { "reason": "Completed", "exitCode": 0 } }
                }]
            }
        }));
        let p_succ =
            project_dynamic_object(&ContextId::new("live"), "v1", "Pod", "pods", &succeeded);
        assert_eq!(p_succ.status_label, "Succeeded");
        assert_eq!(p_succ.health, HealthStatus::Info);

        let crash = dyn_obj_without_types(json!({
            "metadata": { "name": "bad-pod", "namespace": "app", "uid": "u3" },
            "spec": { "containers": [{ "name": "app", "image": "app:1" }] },
            "status": {
                "phase": "Running",
                "containerStatuses": [{
                    "name": "app",
                    "ready": false,
                    "restartCount": 6,
                    "state": { "waiting": { "reason": "CrashLoopBackOff" } }
                }]
            }
        }));
        let p_crash = project_dynamic_object(&ContextId::new("live"), "v1", "Pod", "pods", &crash);
        assert_eq!(p_crash.status_label, "CrashLoopBackOff");
        assert_eq!(p_crash.health, HealthStatus::Danger);

        // Healthy currently-Running pod with historical OOMKilled lastState must stay Running/Healthy
        let recovered = dyn_obj_without_types(json!({
            "metadata": { "name": "recovered-pod", "namespace": "app", "uid": "u4" },
            "spec": { "nodeName": "node-cp-1", "containers": [{ "name": "app", "image": "app:1" }] },
            "status": {
                "phase": "Running",
                "containerStatuses": [{
                    "name": "app",
                    "ready": true,
                    "restartCount": 1,
                    "state": { "running": { "startedAt": "2026-01-02T00:00:00Z" } },
                    "lastState": { "terminated": { "reason": "OOMKilled", "exitCode": 137 } }
                }]
            }
        }));
        let p_rec = project_dynamic_object(&ContextId::new("live"), "v1", "Pod", "pods", &recovered);
        assert_eq!(p_rec.status_label, "Running");
        assert_eq!(p_rec.health, HealthStatus::Healthy);
        // but its last termination must still be reported
        let last = p_rec.containers[0].last_termination.as_ref().unwrap();
        assert_eq!(last.reason.as_deref(), Some("OOMKilled"));
        assert_eq!(last.exit_code, Some(137));
    }

    #[test]
    fn projects_live_deployment_states_and_injects_yaml_gvk() {
        let healthy = dyn_obj_without_types(json!({
            "metadata": { "name": "litellm", "namespace": "ai-gateway", "uid": "d1", "generation": 3 },
            "spec": { "replicas": 2 },
            "status": {
                "observedGeneration": 3,
                "replicas": 2,
                "readyReplicas": 2,
                "availableReplicas": 2,
                "updatedReplicas": 2,
                "conditions": [
                    { "type": "Available", "status": "True" },
                    { "type": "Progressing", "status": "True", "reason": "NewReplicaSetAvailable" }
                ]
            }
        }));
        let sum = project_dynamic_object(
            &ContextId::new("live"),
            "apps/v1",
            "Deployment",
            "deployments",
            &healthy,
        );
        assert_eq!(sum.resource_ref.api_version, "apps/v1");
        assert_eq!(sum.resource_ref.kind, "Deployment");
        assert_eq!(sum.status_label, "Healthy");
        assert_eq!(sum.health, HealthStatus::Healthy);
        assert_eq!(sum.replicas_ready, Some(2));
        assert_eq!(sum.replicas_desired, Some(2));

        let detail = build_resource_detail(
            &ContextId::new("live"),
            "apps/v1",
            "Deployment",
            "deployments",
            &healthy,
            vec![],
        );
        assert!(detail.yaml.contains("apiVersion: apps/v1"));
        assert!(detail.yaml.contains("kind: Deployment"));
        assert!(!detail.metrics_note.is_empty());
    }

    #[test]
    fn an_update_that_is_held_back_on_purpose_is_healthy() {
        let label = |kind: &str, strategy: serde_json::Value, updated: i32, ready: i32| {
            let object = dyn_obj_without_types(json!({
                "metadata": { "name": "driver", "namespace": "gpu", "uid": "w" },
                "spec": { "replicas": 3, "updateStrategy": strategy },
                "status": {
                    "readyReplicas": ready, "availableReplicas": ready, "updatedReplicas": updated,
                    "desiredNumberScheduled": 3, "numberReady": ready, "numberAvailable": ready,
                    "updatedNumberScheduled": updated
                }
            }));
            let plural = format!("{}s", kind.to_lowercase());
            let context = ContextId::new("live");
            project_dynamic_object(&context, "apps/v1", kind, &plural, &object).status_label
        };
        let on_delete = json!({ "type": "OnDelete" });
        let rolling = json!({ "type": "RollingUpdate" });
        let partition =
            |n: i32| json!({ "type": "RollingUpdate", "rollingUpdate": { "partition": n } });
        for kind in ["StatefulSet", "DaemonSet"] {
            assert_eq!(label(kind, on_delete.clone(), 1, 3), "Healthy");
            assert_eq!(label(kind, on_delete.clone(), 1, 2), "Progressing");
            assert_eq!(label(kind, rolling.clone(), 1, 3), "Progressing");
            assert_eq!(label(kind, rolling.clone(), 3, 3), "Healthy");
        }
        assert_eq!(label("StatefulSet", partition(2), 1, 3), "Healthy");
        assert_eq!(label("StatefulSet", partition(1), 1, 3), "Progressing");
        assert_eq!(label("StatefulSet", partition(9), 0, 3), "Healthy");
    }

    #[test]
    fn projects_rbac_and_config_without_fake_active_or_metrics() {
        let role = dyn_obj_without_types(json!({
            "metadata": { "name": "reader", "namespace": "ai-gateway", "uid": "r1" },
            "rules": [
                { "apiGroups": [""], "resources": ["pods"], "verbs": ["get", "list"] },
                { "apiGroups": ["apps"], "resources": ["deployments"], "verbs": ["get"] }
            ]
        }));
        let detail = build_resource_detail(
            &ContextId::new("live"),
            "rbac.authorization.k8s.io/v1",
            "Role",
            "roles",
            &role,
            vec![],
        );
        assert_eq!(detail.summary.resource_ref.kind, "Role");
        assert_eq!(
            detail.summary.resource_ref.api_version,
            "rbac.authorization.k8s.io/v1"
        );
        assert_eq!(detail.summary.status_label, "2 rules");
        assert!(detail.metrics_note.is_empty());

        let cm = dyn_obj_without_types(json!({
            "metadata": { "name": "app-cfg", "namespace": "default", "uid": "cm1" },
            "data": { "a": "1", "b": "2" }
        }));
        let cm_detail = build_resource_detail(
            &ContextId::new("live"),
            "v1",
            "ConfigMap",
            "configmaps",
            &cm,
            vec![],
        );
        assert_eq!(cm_detail.summary.status_label, "2 keys");
        assert!(cm_detail.metrics_note.is_empty());
    }

    #[test]
    fn evaluates_crd_additional_printer_columns_and_scalar_fallbacks() {
        let crd_obj = dyn_obj_without_types(json!({
            "metadata": { "name": "rke2-coredns", "namespace": "kube-system", "uid": "addon-1" },
            "spec": {
                "source": "/var/lib/rancher/rke2/server/manifests/rke2-coredns.yaml",
                "checksum": "abc123def456"
            },
            "status": {
                "ready": true,
                "conditions": [
                    { "type": "Ready", "status": "True", "message": "Synced" }
                ]
            }
        }));

        let mut summary = project_dynamic_object(
            &ContextId::new("live"),
            "k3s.cattle.io/v1",
            "Addon",
            "addons",
            &crd_obj,
        );
        let cols = vec![
            wackops_domain::PrinterColumnSpec {
                name: "Source".into(),
                json_path: ".spec.source".into(),
                col_type: "string".into(),
                priority: 0,
            },
            wackops_domain::PrinterColumnSpec {
                name: "Ready".into(),
                json_path: ".status.conditions[?(@.type==\"Ready\")].status".into(),
                col_type: "string".into(),
                priority: 0,
            },
            wackops_domain::PrinterColumnSpec {
                name: "Checksum".into(),
                json_path: ".spec.checksum".into(),
                col_type: "string".into(),
                priority: 0,
            },
        ];
        apply_printer_columns(&mut summary, &crd_obj, &cols);
        assert_eq!(
            summary.summary_fields.get("Source").map(String::as_str),
            Some("/var/lib/rancher/rke2/server/manifests/rke2-coredns.yaml")
        );
        assert_eq!(
            summary.summary_fields.get("Ready").map(String::as_str),
            Some("True")
        );
        assert_eq!(
            summary.summary_fields.get("Checksum").map(String::as_str),
            Some("abc123def456")
        );
    }

    #[test]
    fn metrics_note_is_kind_appropriate_for_node_pod_and_workload() {
        let node = dyn_obj_without_types(json!({
            "metadata": { "name": "node-1", "uid": "u-node-1" },
            "status": { "conditions": [{ "type": "Ready", "status": "True" }] }
        }));
        let node_detail = build_resource_detail(&ContextId::new("live"), "v1", "Node", "nodes", &node, vec![]);
        assert!(node_detail.metrics_note.contains("node capacity"));
        assert!(!node_detail.metrics_note.to_lowercase().contains("container"));

        let pod = dyn_obj_without_types(json!({
            "metadata": { "name": "api-0", "namespace": "default", "uid": "u-pod-1" },
            "status": { "phase": "Running" }
        }));
        let pod_detail = build_resource_detail(&ContextId::new("live"), "v1", "Pod", "pods", &pod, vec![]);
        assert!(pod_detail.metrics_note.contains("container spec requests/limits"));

        let dep = dyn_obj_without_types(json!({
            "metadata": { "name": "web", "namespace": "default", "uid": "u-dep-1" }
        }));
        let dep_detail = build_resource_detail(
            &ContextId::new("live"),
            "apps/v1",
            "Deployment",
            "deployments",
            &dep,
            vec![],
        );
        assert!(dep_detail.metrics_note.contains("pod templates"));

        // The app never checks for metrics-server, so it must not say anything about it
        for detail in [node_detail, pod_detail, dep_detail] {
            assert!(!detail.metrics_note.contains("metrics-server"));
        }
    }

    #[test]
    fn queues_and_their_workloads_show_their_state() {
        let active =
            |status: &str| json!({ "conditions": [{ "type": "Active", "status": status }] });
        for (kind, status, label, health) in [
            (
                "ClusterQueue",
                active("True"),
                "Active",
                HealthStatus::Healthy,
            ),
            (
                "LocalQueue",
                active("True"),
                "Active",
                HealthStatus::Healthy,
            ),
            (
                "LocalQueue",
                active("False"),
                "Not Active",
                HealthStatus::Danger,
            ),
            ("Workload", json!({}), "Pending", HealthStatus::Warning),
        ] {
            let object = dyn_obj_without_types(json!({
                "metadata": { "name": "research" }, "spec": {}, "status": status
            }));
            let (context, version) = (ContextId::new("live"), "kueue.x-k8s.io/v1beta2");
            let row = project_dynamic_object(&context, version, kind, "", &object);
            assert_eq!(
                (row.status_label.as_str(), row.health),
                (label, health),
                "{kind}"
            );
            // Another product can have kinds with these names
            let other = project_dynamic_object(&context, "example.com/v1", kind, "", &object);
            assert_ne!(other.status_label, label, "{kind}");
            assert_eq!(other.gpu, None);
        }
    }

    #[test]
    fn a_scaled_object_shows_what_it_does() {
        for (active, label, health) in [
            ("True", "Active", HealthStatus::Healthy),
            ("False", "Idle", HealthStatus::Info),
        ] {
            let scaler = dyn_obj_without_types(json!({
                "metadata": { "name": "chat", "namespace": "ai" },
                "status": { "conditions": [
                    { "type": "Ready", "status": "True" }, { "type": "Active", "status": active }
                ] }
            }));
            let (version, kind) = ("keda.sh/v1alpha1", "ScaledObject");
            let context = ContextId::new("live");
            let row = project_dynamic_object(&context, version, kind, "scaledobjects", &scaler);
            assert_eq!((row.status_label.as_str(), row.health), (label, health));
        }
    }

    #[test]
    fn secret_rows_and_detail_show_only_known_safe_annotation_values() {
        const LEAK: &str = "RFVNTVktVkFMVUU=";
        let secret = dyn_obj_without_types(json!({
            "metadata": {
                "name": "db",
                "namespace": "payments",
                "annotations": {
                    "argocd.argoproj.io/tracking-id": "payments-app:/Secret:payments/db",
                    "kubectl.kubernetes.io/last-applied-configuration":
                        format!("{{\"data\":{{\"password\":\"{LEAK}\"}}}}"),
                    "objectset.rio.cattle.io/applied": LEAK,
                    "openshift.io/token-secret.value": LEAK,
                    "example.com/unknown-tool": LEAK
                }
            },
            "type": "Opaque",
            "data": { "password": LEAK }
        }));
        let ctx = ContextId::new("live");
        let row = project_dynamic_object(&ctx, "v1", "Secret", "secrets", &secret);
        let detail = build_resource_detail(&ctx, "v1", "Secret", "secrets", &secret, vec![]);

        for payload in [
            serde_json::to_string(&row).unwrap(),
            serde_json::to_string(&detail).unwrap(),
        ] {
            assert!(!payload.contains(LEAK), "{payload}");
            assert!(payload.contains("payments-app:/Secret:payments/db"));
        }
        assert_eq!(row.gitops_owner().unwrap().tool, "Argo CD");
    }
}
