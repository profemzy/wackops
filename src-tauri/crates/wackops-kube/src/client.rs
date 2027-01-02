use crate::KubeError;
use crate::gitops::{build_git_patch, with_rejection, without_server_fields};
use crate::helm::decode_helm_secret;
use crate::projection::{apply_printer_columns, build_resource_detail, project_dynamic_object};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use chrono::Utc;
use futures::AsyncBufReadExt;
use k8s_openapi::api::authorization::v1::{
    ResourceAttributes, SelfSubjectAccessReview, SelfSubjectAccessReviewSpec,
};
use k8s_openapi::api::core::v1::{Event, Namespace, Pod, Secret};
use kube::Client;
use kube::api::{
    Api, DeleteParams, DynamicObject, ListParams, LogParams, Patch, PatchParams, PostParams,
    Preconditions, ValidationDirective,
};
use kube::discovery::{ApiCapabilities, ApiGroup, ApiResource, Discovery, Scope};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;
use wackops_domain::{
    ActionExecutionResult, ActionPreview, ApiResourceDescriptor, ContextId, DiffLineKind,
    EventSummary, HelmListResult, MutationKind, MutationRequest, NamespaceScope, PrinterColumnSpec,
    RbacCheckRequest, RbacVerdict, ResourceDetail, ResourceRef, ResourceSummary, SemanticDiffLine,
};

pub async fn fetch_kubernetes_version(client: &Client) -> Result<String, KubeError> {
    let info = client
        .apiserver_version()
        .await
        .map_err(KubeError::from_kube)?;
    Ok(info.git_version)
}

pub async fn discover_api_resources(
    client: &Client,
) -> Result<Vec<ApiResourceDescriptor>, KubeError> {
    let discovery = Discovery::new(client.clone())
        .run_aggregated()
        .await
        .map_err(KubeError::from_kube)?;

    // Best-effort read of CRD additionalPrinterColumns so CRD tables show native domain columns
    let crd_columns = fetch_crd_printer_columns(client).await;

    let mut descriptors = Vec::new();
    for group in discovery.groups() {
        for (ar, caps) in served_resources(group) {
            let is_crd = !ar.group.is_empty()
                && !matches!(
                    ar.group.as_str(),
                    "apps"
                        | "batch"
                        | "networking.k8s.io"
                        | "rbac.authorization.k8s.io"
                        | "storage.k8s.io"
                        | "policy"
                        | "autoscaling"
                        | "coordination.k8s.io"
                        | "discovery.k8s.io"
                        | "events.k8s.io"
                        | "node.k8s.io"
                        | "scheduling.k8s.io"
                        | "certificates.k8s.io"
                        | "admissionregistration.k8s.io"
                        | "apiextensions.k8s.io"
                        | "apiregistration.k8s.io"
                        | "authentication.k8s.io"
                        | "authorization.k8s.io"
                );
            let category = categorize_resource(&ar.group, &ar.kind, is_crd);
            let printer_columns = if is_crd {
                crd_columns
                    .get(&(ar.group.clone(), ar.version.clone(), ar.plural.clone()))
                    .cloned()
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            descriptors.push(ApiResourceDescriptor {
                group: ar.group.clone(),
                version: ar.version.clone(),
                api_version: ar.api_version.clone(),
                kind: ar.kind.clone(),
                plural: ar.plural.clone(),
                namespaced: caps.scope == Scope::Namespaced,
                verbs: caps.operations.iter().map(|op| op.to_string()).collect(),
                is_crd,
                category,
                printer_columns,
            });
        }
    }

    descriptors.sort_by(|a, b| a.kind.cmp(&b.kind).then_with(|| a.group.cmp(&b.group)));
    Ok(descriptors)
}

/// Every resource of the group once, in the preferred version if that version has it.
fn served_resources(group: &ApiGroup) -> Vec<(ApiResource, ApiCapabilities)> {
    let mut seen = BTreeSet::new();
    std::iter::once(group.preferred_version_or_latest())
        .chain(group.versions())
        .flat_map(|version| group.versioned_resources(version))
        .filter(|(ar, _)| seen.insert(ar.plural.clone()))
        .collect()
}

async fn fetch_crd_printer_columns(
    client: &Client,
) -> BTreeMap<(String, String, String), Vec<PrinterColumnSpec>> {
    let mut map = BTreeMap::new();
    let ar = ApiResource {
        group: "apiextensions.k8s.io".into(),
        version: "v1".into(),
        api_version: "apiextensions.k8s.io/v1".into(),
        kind: "CustomResourceDefinition".into(),
        plural: "customresourcedefinitions".into(),
    };
    let api: Api<DynamicObject> = Api::all_with(client.clone(), &ar);
    let Ok(list) = api.list(&ListParams::default()).await else {
        return map;
    };
    for crd in list.items {
        let Some(group) = crd.data.pointer("/spec/group").and_then(Value::as_str) else {
            continue;
        };
        let Some(plural) = crd
            .data
            .pointer("/spec/names/plural")
            .and_then(Value::as_str)
        else {
            continue;
        };
        let Some(versions) = crd.data.pointer("/spec/versions").and_then(Value::as_array) else {
            continue;
        };
        for ver in versions {
            let Some(vname) = ver.get("name").and_then(Value::as_str) else {
                continue;
            };
            let cols: Vec<PrinterColumnSpec> = ver
                .get("additionalPrinterColumns")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|c| {
                            let name = c.get("name")?.as_str()?.to_string();
                            let json_path = c.get("jsonPath")?.as_str()?.to_string();
                            let col_type = c
                                .get("type")
                                .and_then(Value::as_str)
                                .unwrap_or("string")
                                .to_string();
                            let priority =
                                c.get("priority").and_then(Value::as_i64).unwrap_or(0) as i32;
                            if name.eq_ignore_ascii_case("age")
                                || json_path.trim() == ".metadata.creationTimestamp"
                            {
                                return None;
                            }
                            Some(PrinterColumnSpec {
                                name,
                                json_path,
                                col_type,
                                priority,
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            if !cols.is_empty() {
                map.insert(
                    (group.to_string(), vname.to_string(), plural.to_string()),
                    cols,
                );
            }
        }
    }
    map
}

fn categorize_resource(group: &str, kind: &str, is_crd: bool) -> String {
    if is_crd {
        return "Custom Resources".to_string();
    }
    match kind {
        "Node" | "Namespace" => "Cluster".into(),
        "Pod" | "Deployment" | "ReplicaSet" | "StatefulSet" | "DaemonSet" | "Job" | "CronJob" => {
            "Workloads".into()
        }
        "Service" | "Ingress" | "NetworkPolicy" | "EndpointSlice" | "Endpoints" => "Network".into(),
        "ConfigMap" | "Secret" | "ResourceQuota" | "LimitRange" => "Configuration".into(),
        "PersistentVolumeClaim" | "PersistentVolume" | "StorageClass" => "Storage".into(),
        "ServiceAccount" | "Role" | "ClusterRole" | "RoleBinding" | "ClusterRoleBinding" => {
            "Access".into()
        }
        "Event" => "Observe".into(),
        _ if group.contains("rbac") => "Access".into(),
        _ => "Other".into(),
    }
}

pub async fn list_namespaces(client: &Client) -> Result<Vec<String>, KubeError> {
    let api: Api<Namespace> = Api::all(client.clone());
    let list = api
        .list(&ListParams::default())
        .await
        .map_err(KubeError::from_kube)?;
    let mut names: Vec<String> = list
        .items
        .into_iter()
        .filter_map(|ns| ns.metadata.name)
        .collect();
    names.sort();
    Ok(names)
}

pub fn api_resource_from_descriptor(desc: &ApiResourceDescriptor) -> ApiResource {
    ApiResource {
        group: desc.group.clone(),
        version: desc.version.clone(),
        api_version: desc.api_version.clone(),
        kind: desc.kind.clone(),
        plural: desc.plural.clone(),
    }
}

pub fn dynamic_api(
    client: &Client,
    ar: &ApiResource,
    namespaced: bool,
    scope: &NamespaceScope,
) -> Api<DynamicObject> {
    if !namespaced {
        Api::all_with(client.clone(), ar)
    } else {
        match scope {
            NamespaceScope::Single { namespace } => {
                Api::namespaced_with(client.clone(), namespace, ar)
            }
            NamespaceScope::AllNamespaces | NamespaceScope::ClusterScoped => {
                Api::all_with(client.clone(), ar)
            }
        }
    }
}

pub async fn list_dynamic_resources(
    client: &Client,
    context_id: &ContextId,
    desc: &ApiResourceDescriptor,
    scope: &NamespaceScope,
) -> Result<Vec<ResourceSummary>, KubeError> {
    let ar = api_resource_from_descriptor(desc);
    let api = dynamic_api(client, &ar, desc.namespaced, scope);
    let list = api
        .list(&ListParams::default())
        .await
        .map_err(KubeError::from_kube)?;

    let mut items: Vec<ResourceSummary> = list
        .items
        .iter()
        .map(|obj| {
            let mut summary = project_dynamic_object(
                context_id,
                &desc.api_version,
                &desc.kind,
                &desc.plural,
                obj,
            );
            if desc.is_crd && !desc.printer_columns.is_empty() {
                apply_printer_columns(&mut summary, obj, &desc.printer_columns);
            }
            summary
        })
        .collect();
    items.sort_by(|a, b| {
        a.resource_ref
            .namespace
            .cmp(&b.resource_ref.namespace)
            .then_with(|| a.resource_ref.name.cmp(&b.resource_ref.name))
    });
    Ok(items)
}

/// Reads one object without its events.
pub async fn get_resource_summary(
    client: &Client,
    target: &ResourceRef,
) -> Result<ResourceSummary, KubeError> {
    let api = target_api(client, target, target.namespace.is_some());
    let obj = api.get(&target.name).await.map_err(KubeError::from_kube)?;
    Ok(project_dynamic_object(
        &target.context_id,
        &target.api_version,
        &target.kind,
        &target.plural,
        &obj,
    ))
}

/// Pods of all namespaces on one node.
/// ResourceSlices name their node in the same field as Pods.
pub async fn list_slices_on_node(
    client: &Client,
    context_id: &ContextId,
    desc: &ApiResourceDescriptor,
    node: &str,
) -> Result<Vec<ResourceSummary>, KubeError> {
    let slices = api_resource_from_descriptor(desc);
    let api: Api<DynamicObject> = Api::all_with(client.clone(), &slices);
    let on_node = ListParams::default().fields(&format!("spec.nodeName={node}"));
    let list = api.list(&on_node).await.map_err(KubeError::from_kube)?;
    let project = |slice| {
        let (version, kind, plural) = (&desc.api_version, &desc.kind, &desc.plural);
        project_dynamic_object(context_id, version, kind, plural, slice)
    };
    Ok(list.items.iter().map(project).collect())
}

pub async fn list_pods_on_node(
    client: &Client,
    context_id: &ContextId,
    node: &str,
) -> Result<Vec<ResourceSummary>, KubeError> {
    let pods = ApiResource::erase::<Pod>(&());
    let api: Api<DynamicObject> = Api::all_with(client.clone(), &pods);
    let on_node = ListParams::default().fields(&format!("spec.nodeName={node}"));
    let list = api.list(&on_node).await.map_err(KubeError::from_kube)?;
    let project = |pod| project_dynamic_object(context_id, "v1", "Pod", "pods", pod);
    Ok(list.items.iter().map(project).collect())
}

pub async fn get_resource_detail(
    client: &Client,
    target: &ResourceRef,
    namespaced: bool,
) -> Result<ResourceDetail, KubeError> {
    let api = target_api(client, target, namespaced);

    let obj = api.get(&target.name).await.map_err(KubeError::from_kube)?;
    let (events, events_error) = match list_events_for_object(
        client,
        target.namespace.as_deref(),
        &target.kind,
        &target.name,
    )
    .await
    {
        Ok(events) => (events, None),
        Err(e) => (Vec::new(), Some(e.to_error_detail())),
    };

    let mut detail = build_resource_detail(
        &target.context_id,
        &target.api_version,
        &target.kind,
        &target.plural,
        &obj,
        events,
    );
    detail.events_error = events_error;
    Ok(detail)
}

pub async fn reveal_secret_key(
    client: &Client,
    namespace: &str,
    secret_name: &str,
    key: &str,
) -> Result<String, KubeError> {
    let api: Api<Secret> = Api::namespaced(client.clone(), namespace);
    let secret = api.get(secret_name).await.map_err(KubeError::from_kube)?;
    let bytes = secret
        .data
        .as_ref()
        .and_then(|d| d.get(key))
        .ok_or_else(|| {
            KubeError::NotFound(format!("Key '{key}' not found in Secret '{secret_name}'"))
        })?;
    match String::from_utf8(bytes.0.clone()) {
        Ok(text) => Ok(text),
        Err(_) => Ok(format!(
            "<binary {} bytes, base64>: {}",
            bytes.0.len(),
            STANDARD.encode(&bytes.0)
        )),
    }
}

pub async fn list_events(
    client: &Client,
    scope: &NamespaceScope,
) -> Result<Vec<EventSummary>, KubeError> {
    let api: Api<Event> = match scope {
        NamespaceScope::Single { namespace } => Api::namespaced(client.clone(), namespace),
        _ => Api::all(client.clone()),
    };
    let list = api
        .list(&ListParams::default())
        .await
        .map_err(KubeError::from_kube)?;
    let mut events: Vec<EventSummary> = list.items.into_iter().map(event_to_summary).collect();
    events.sort_by(|a, b| b.last_seen.cmp(&a.last_seen));
    Ok(events)
}

async fn list_events_for_object(
    client: &Client,
    namespace: Option<&str>,
    kind: &str,
    name: &str,
) -> Result<Vec<EventSummary>, KubeError> {
    let api: Api<Event> = match namespace {
        Some(ns) => Api::namespaced(client.clone(), ns),
        None => Api::all(client.clone()),
    };
    let selector = format!("involvedObject.kind={kind},involvedObject.name={name}");
    let lp = ListParams::default().fields(&selector);
    let list = api.list(&lp).await.map_err(KubeError::from_kube)?;
    let mut out: Vec<EventSummary> = list.items.into_iter().map(event_to_summary).collect();
    out.sort_by(|a, b| b.last_seen.cmp(&a.last_seen));
    Ok(out)
}

fn event_to_summary(ev: Event) -> EventSummary {
    // Newer events have no first and last time. They count repeats in `series` instead.
    let is_series = ev.series.is_some();
    let series = ev.series.unwrap_or_default();
    let event_time = ev.event_time.map(|t| t.0.to_string());
    EventSummary {
        uid: ev
            .metadata
            .uid
            .unwrap_or_else(|| Uuid::new_v4().to_string()),
        event_type: ev.type_.unwrap_or_else(|| "Normal".to_string()),
        reason: ev.reason.unwrap_or_else(|| "Event".to_string()),
        message: ev.message.unwrap_or_default(),
        count: ev.count.or(series.count).unwrap_or(1),
        first_seen: ev
            .first_timestamp
            .map(|t| t.0.to_string())
            .or_else(|| event_time.clone()),
        last_seen: ev
            .last_timestamp
            .map(|t| t.0.to_string())
            .or_else(|| series.last_observed_time.map(|t| t.0.to_string()))
            .or(event_time),
        involved_kind: ev.involved_object.kind.unwrap_or_else(|| "Object".into()),
        involved_name: ev.involved_object.name.unwrap_or_default(),
        involved_namespace: ev.involved_object.namespace,
        source_component: ev.source.and_then(|s| s.component),
        involved_api_version: ev.involved_object.api_version.filter(|v| !v.is_empty()),
        involved_uid: ev.involved_object.uid.filter(|uid| !uid.is_empty()),
        is_series,
    }
}

pub async fn list_helm_releases(
    client: &Client,
    scope: &NamespaceScope,
) -> Result<HelmListResult, KubeError> {
    let api: Api<Secret> = match scope {
        NamespaceScope::Single { namespace } => Api::namespaced(client.clone(), namespace),
        _ => Api::all(client.clone()),
    };
    let lp = ListParams::default().labels("owner=helm");
    let list = api.list(&lp).await.map_err(KubeError::from_kube)?;

    let mut latest_by_key: BTreeMap<(String, String), wackops_domain::HelmReleaseSummary> =
        BTreeMap::new();
    let mut warnings = Vec::new();

    for secret in list.items {
        if secret.type_.as_deref() != Some("helm.sh/release.v1") {
            continue;
        }
        match decode_helm_secret(&secret) {
            Ok(rel) => {
                let key = (rel.namespace.clone(), rel.name.clone());
                let replace = latest_by_key
                    .get(&key)
                    .is_none_or(|existing| rel.revision > existing.revision);
                if replace {
                    latest_by_key.insert(key, rel);
                }
            }
            Err(w) => warnings.push(w),
        }
    }

    Ok(HelmListResult {
        releases: latest_by_key.into_values().collect(),
        decode_warnings: warnings,
        mode_label: "View-only (Helm v3 Secret decoder)".to_string(),
    })
}

/// Lists all stored revisions for a single Helm v3 release in descending revision order.
pub async fn list_helm_release_revisions(
    client: &Client,
    namespace: &str,
    release_name: &str,
) -> Result<Vec<wackops_domain::HelmReleaseSummary>, KubeError> {
    let api: Api<Secret> = Api::namespaced(client.clone(), namespace);
    let label_selector = format!("owner=helm,name={release_name}");
    let lp = ListParams::default().labels(&label_selector);
    let list = api.list(&lp).await.map_err(KubeError::from_kube)?;

    let mut revisions = Vec::new();
    for secret in list.items {
        if secret.type_.as_deref() != Some("helm.sh/release.v1") {
            continue;
        }
        if let Ok(rel) = decode_helm_secret(&secret)
            && rel.name == release_name
        {
            revisions.push(rel);
        }
    }
    revisions.sort_by_key(|r| std::cmp::Reverse(r.revision));
    Ok(revisions)
}

pub async fn check_rbac(client: &Client, req: &RbacCheckRequest) -> RbacVerdict {
    let api: Api<SelfSubjectAccessReview> = Api::all(client.clone());
    let ssar = SelfSubjectAccessReview {
        spec: SelfSubjectAccessReviewSpec {
            resource_attributes: Some(ResourceAttributes {
                group: if req.group.is_empty() {
                    None
                } else {
                    Some(req.group.clone())
                },
                namespace: req.namespace.clone(),
                resource: Some(req.resource.clone()),
                subresource: req.subresource.clone(),
                verb: Some(req.verb.clone()),
                name: req.name.clone(),
                ..Default::default()
            }),
            ..Default::default()
        },
        ..Default::default()
    };

    match api.create(&PostParams::default(), &ssar).await {
        Ok(res) => {
            if let Some(status) = res.status {
                if status.allowed {
                    RbacVerdict::Allowed
                } else {
                    RbacVerdict::Denied {
                        reason: status.reason.unwrap_or_else(|| {
                            format!(
                                "API server denied '{}' on '{}' in namespace '{}'",
                                req.verb,
                                req.resource,
                                req.namespace.as_deref().unwrap_or("<cluster>")
                            )
                        }),
                    }
                }
            } else {
                RbacVerdict::Unknown {
                    error: "SelfSubjectAccessReview returned empty status".into(),
                }
            }
        }
        Err(e) => {
            let ke = KubeError::from_kube(e);
            RbacVerdict::Unknown {
                error: ke.to_string(),
            }
        }
    }
}

pub async fn fetch_pod_logs_once(
    client: &Client,
    namespace: &str,
    pod_name: &str,
    container: Option<String>,
    previous: bool,
    timestamps: bool,
    tail_lines: i64,
) -> Result<Vec<String>, KubeError> {
    let api: Api<Pod> = Api::namespaced(client.clone(), namespace);
    let lp = LogParams {
        container,
        previous,
        timestamps,
        tail_lines: Some(tail_lines.clamp(10, 5000)),
        follow: false,
        ..Default::default()
    };
    let text = api
        .logs(pod_name, &lp)
        .await
        .map_err(KubeError::from_kube)?;
    Ok(text.lines().map(String::from).collect())
}

pub async fn open_pod_log_stream(
    client: &Client,
    namespace: &str,
    pod_name: &str,
    container: Option<String>,
    previous: bool,
    timestamps: bool,
    tail_lines: i64,
) -> Result<impl futures::AsyncBufRead + Unpin + use<>, KubeError> {
    let api: Api<Pod> = Api::namespaced(client.clone(), namespace);
    let lp = LogParams {
        container,
        previous,
        timestamps,
        tail_lines: Some(tail_lines.clamp(10, 2000)),
        follow: true,
        ..Default::default()
    };
    api.log_stream(pod_name, &lp)
        .await
        .map_err(KubeError::from_kube)
}

pub async fn read_next_log_line<R: futures::AsyncBufRead + Unpin>(
    reader: &mut R,
) -> std::io::Result<Option<String>> {
    let mut line = String::new();
    let n = reader.read_line(&mut line).await?;
    if n == 0 {
        Ok(None)
    } else {
        while line.ends_with('\n') || line.ends_with('\r') {
            line.pop();
        }
        Ok(Some(line))
    }
}

fn target_api(client: &Client, target: &ResourceRef, namespaced: bool) -> Api<DynamicObject> {
    let (group, version) = split_api_version(&target.api_version);
    let ar = ApiResource {
        group,
        version,
        api_version: target.api_version.clone(),
        kind: target.kind.clone(),
        plural: target.plural.clone(),
    };
    if namespaced {
        let namespace = target.namespace.as_deref().unwrap_or("default");
        Api::namespaced_with(client.clone(), namespace, &ar)
    } else {
        Api::all_with(client.clone(), &ar)
    }
}

fn summarize(target: &ResourceRef, object: &DynamicObject) -> ResourceSummary {
    project_dynamic_object(
        &target.context_id,
        &target.api_version,
        &target.kind,
        &target.plural,
        object,
    )
}

/// Deletes dependent objects too, like kubectl. By default the API keeps the Pods of a Job.
fn delete_params() -> DeleteParams {
    DeleteParams::background()
}

pub async fn preview_mutation(
    client: &Client,
    req: &MutationRequest,
    write_mode_active: bool,
    namespaced: bool,
) -> Result<ActionPreview, KubeError> {
    let (group, _) = split_api_version(&req.target.api_version);
    let api = target_api(client, &req.target, namespaced);

    let mut req = req.clone();
    let mut existing = None;
    if req.mutation_kind == MutationKind::PatchYaml {
        refuse_placeholders(&parse_yaml_of(&req, namespaced)?)?;
        existing = api
            .get_opt(&req.target.name)
            .await
            .map_err(KubeError::from_kube)?;
        if existing.is_none() {
            req.mutation_kind = MutationKind::CreateYaml;
        }
    }
    let req = &req;

    let rbac_verdict = check_rbac(
        client,
        &RbacCheckRequest {
            context_id: req.context_id.clone(),
            namespace: req.target.namespace.clone(),
            verb: req.mutation_kind.k8s_verb().to_string(),
            group,
            resource: req.target.plural.clone(),
            subresource: None,
            name: if req.mutation_kind == MutationKind::CreateYaml {
                None
            } else {
                Some(req.target.name.clone())
            },
        },
    )
    .await;

    let mut diff_lines = Vec::new();
    let mut impact_lines = Vec::new();
    let mut security_warnings = Vec::new();
    let mut is_noop = false;
    // Carries the identity this preview read. Scale and ConfigMap writes fail if the version has
    // changed, and a delete fails if the object was recreated under the same name.
    let mut target = req.target.clone();
    let mut live = None;
    let mut after = None;
    // The YAML asks for a change, but the cluster would leave the object as it is
    let mut keeps_all = false;
    let now = Utc::now().to_rfc3339();
    let summary;

    let dry_run_result: Result<String, KubeError> = match req.mutation_kind {
        MutationKind::Scale => {
            let desired = req.desired_replicas.unwrap_or(1).max(0);
            let current_obj = api
                .get(&req.target.name)
                .await
                .map_err(KubeError::from_kube)?;
            live = Some(current_obj.clone());
            target.resource_version = current_obj.metadata.resource_version.clone();
            let current = current_obj
                .data
                .pointer("/spec/replicas")
                .and_then(Value::as_i64)
                .unwrap_or(1) as i32;
            is_noop = current == desired;
            summary = format!(
                "Scale {} '{}' desired replicas: {} -> {}",
                req.target.kind, req.target.name, current, desired
            );
            diff_lines.push(SemanticDiffLine {
                kind: if is_noop {
                    DiffLineKind::Context
                } else {
                    DiffLineKind::Modified
                },
                path: "spec.replicas".into(),
                old_value: Some(current.to_string()),
                new_value: Some(desired.to_string()),
                display: format!("spec.replicas: {current} -> {desired}"),
            });
            let delta = desired - current;
            if delta > 0 {
                impact_lines.push(format!(
                    "Requests {delta} additional replica(s) (desired replicas {current} -> {desired})."
                ));
            } else if delta < 0 {
                impact_lines.push(format!(
                    "Terminates {} replica(s) (desired replicas {current} -> {desired}).",
                    delta.abs()
                ));
            } else {
                impact_lines.push("No change: desired replicas already match current spec.".into());
            }
            let patch = json!({ "spec": { "replicas": desired } });
            if is_noop {
                Ok("Skipped dry-run (no-op change).".into())
            } else {
                api.patch(
                    &req.target.name,
                    &PatchParams::apply(FIELD_MANAGER).dry_run(),
                    &Patch::Merge(&patch),
                )
                .await
                .map(|_| "Server-side dry-run passed.".to_string())
                .map_err(KubeError::from_kube)
            }
        }
        MutationKind::Restart => {
            live = Some(
                api.get(&req.target.name)
                    .await
                    .map_err(KubeError::from_kube)?,
            );
            summary = format!("Rollout restart {} '{}'", req.target.kind, req.target.name);
            diff_lines.push(SemanticDiffLine {
                kind: DiffLineKind::Modified,
                path: "spec.template.metadata.annotations['kubectl.kubernetes.io/restartedAt']"
                    .into(),
                old_value: None,
                new_value: Some(now.clone()),
                display: format!("spec.template.metadata.annotations.restartedAt = {now}"),
            });
            impact_lines.push(
                "Triggers a rolling recreation of pods controlled by this workload according to its update strategy."
                    .into(),
            );
            let patch = json!({
                "spec": {
                    "template": {
                        "metadata": {
                            "annotations": {
                                "kubectl.kubernetes.io/restartedAt": now
                            }
                        }
                    }
                }
            });
            api.patch(
                &req.target.name,
                &PatchParams::apply(FIELD_MANAGER).dry_run(),
                &Patch::Merge(&patch),
            )
            .await
            .map(|_| "Server-side dry-run passed.".to_string())
            .map_err(KubeError::from_kube)
        }
        MutationKind::SuspendCronJob | MutationKind::ResumeCronJob => {
            let suspend = req.mutation_kind == MutationKind::SuspendCronJob;
            let current_obj = api
                .get(&req.target.name)
                .await
                .map_err(KubeError::from_kube)?;
            live = Some(current_obj.clone());
            target.resource_version = current_obj.metadata.resource_version.clone();
            let current = current_obj
                .data
                .pointer("/spec/suspend")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            is_noop = current == suspend;
            summary = format!(
                "{} CronJob '{}'",
                if suspend { "Suspend" } else { "Resume" },
                req.target.name
            );
            diff_lines.push(SemanticDiffLine {
                kind: if is_noop {
                    DiffLineKind::Context
                } else {
                    DiffLineKind::Modified
                },
                path: "spec.suspend".into(),
                old_value: Some(current.to_string()),
                new_value: Some(suspend.to_string()),
                display: format!("spec.suspend: {current} -> {suspend}"),
            });
            impact_lines.push(if suspend {
                "Prevents future scheduled Job executions; running Jobs are not terminated.".into()
            } else {
                "Re-enables future scheduled Job executions on this CronJob.".into()
            });
            let patch = json!({ "spec": { "suspend": suspend } });
            if is_noop {
                Ok("Skipped dry-run (no-op change).".into())
            } else {
                api.patch(
                    &req.target.name,
                    &PatchParams::apply(FIELD_MANAGER).dry_run(),
                    &Patch::Merge(&patch),
                )
                .await
                .map(|_| "Server-side dry-run passed.".to_string())
                .map_err(KubeError::from_kube)
            }
        }
        MutationKind::Delete => {
            summary = format!("Delete {} '{}'", req.target.kind, req.target.name);
            diff_lines.push(SemanticDiffLine {
                kind: DiffLineKind::Removed,
                path: format!("{}/{}", req.target.kind, req.target.name),
                old_value: Some(req.target.name.clone()),
                new_value: None,
                display: format!("- {} {}", req.target.kind, req.target.name),
            });
            impact_lines.push(format!(
                "Permanently deletes {} '{}' in {}. Dependent objects with ownerReferences may be garbage collected.",
                req.target.kind,
                req.target.name,
                req.target.namespace.as_deref().unwrap_or("cluster scope")
            ));
            let current_obj = api
                .get(&req.target.name)
                .await
                .map_err(KubeError::from_kube)?;
            live = Some(current_obj.clone());
            target.uid = current_obj.metadata.uid.unwrap_or_default();
            target.resource_version = current_obj.metadata.resource_version;
            let both_known = !req.target.uid.is_empty() && !target.uid.is_empty();
            if both_known && req.target.uid != target.uid {
                Err(KubeError::Conflict(format!(
                    "This {} was deleted and recreated under the same name since you opened it. Close this preview and refresh the resource.",
                    req.target.kind
                )))
            } else {
                api.delete(&req.target.name, &delete_params().dry_run())
                    .await
                    .map(|_| "Server-side dry-run delete passed.".to_string())
                    .map_err(KubeError::from_kube)
            }
        }
        MutationKind::PatchConfigMap => {
            let new_data = req.config_map_data.clone().unwrap_or_default();
            let current_obj = api
                .get(&req.target.name)
                .await
                .map_err(KubeError::from_kube)?;
            live = Some(current_obj.clone());
            target.resource_version = current_obj.metadata.resource_version.clone();
            let mut old_data = BTreeMap::new();
            if let Some(m) = current_obj.data.get("data").and_then(Value::as_object) {
                for (k, v) in m {
                    old_data.insert(k.clone(), v.as_str().unwrap_or("").to_string());
                }
            }
            diff_lines = diff_string_maps("data", &old_data, &new_data);
            is_noop = diff_lines.is_empty();
            summary = format!(
                "Update ConfigMap '{}' ({} key changes)",
                req.target.name,
                diff_lines.len()
            );
            impact_lines.push(
                "Updates ConfigMap keys. Mounted volumes refresh asynchronously; env vars require Pod restart."
                    .into(),
            );
            let patch = json!({ "data": new_data });
            if is_noop {
                Ok("Skipped dry-run (no-op change).".into())
            } else {
                api.patch(
                    &req.target.name,
                    &PatchParams::apply(FIELD_MANAGER).dry_run(),
                    &Patch::Merge(&patch),
                )
                .await
                .map(|_| "Server-side dry-run passed.".to_string())
                .map_err(KubeError::from_kube)
            }
        }
        MutationKind::CreateYaml => {
            let parsed = without_server_fields(&parse_yaml_of(req, namespaced)?);
            summary = format!("Create YAML for {} '{}'", req.target.kind, req.target.name);
            impact_lines.push("Creates a new object from this YAML.".into());
            diff_lines = diff_json_values("", &json!({}), &parsed);
            security_warnings = lint_k8s_security_risks(&req.target.kind, None, &parsed);
            create_object(client, &api, &parsed, true)
                .await
                .map(|_| "Server-side dry-run create passed.".to_string())
                .map_err(KubeError::from_kube)
        }
        MutationKind::ApplyYaml | MutationKind::PatchYaml => {
            let parsed = parse_yaml_of(req, namespaced)?;
            let current_obj = match existing {
                Some(object) => object,
                None => api
                    .get(&req.target.name)
                    .await
                    .map_err(KubeError::from_kube)?,
            };
            live = Some(current_obj.clone());
            let current = serde_json::to_value(&current_obj).unwrap_or_default();
            let partial = req.mutation_kind == MutationKind::PatchYaml;
            let asked;
            let dry_run;
            let mut partial_changes = None;
            if partial {
                summary = format!("Change {} '{}' with YAML", req.target.kind, req.target.name);
                impact_lines.push(
                    "Changes only the fields in this YAML. To remove a field, set it to null."
                        .into(),
                );
                target.uid = current_obj.metadata.uid.clone().unwrap_or_default();
                target.resource_version = current_obj.metadata.resource_version.clone();
                let changes = partial_change(&parsed, &target);
                asked = merge_partial(&current, &changes);
                dry_run = patch_fields(&api, &req.target.name, &changes, true).await;
                partial_changes = Some(changes);
            } else {
                summary = format!("Apply YAML for {} '{}'", req.target.kind, req.target.name);
                impact_lines.push("Applies manifest with Server-Side Apply (force: false) to surface field-manager conflicts.".into());
                asked = parsed;
                let params = PatchParams::apply(apply_manager(&current_obj)).dry_run();
                let patch = Patch::Apply(&asked);
                dry_run = api.patch(&req.target.name, &params, &patch).await;
            }
            // The cluster decides what a change really does, such as which fields and entries stay
            let asked_lines = diff_json_values("", &current, &asked);
            let (result, outcome) = match dry_run {
                Ok(object) => {
                    let result = serde_json::to_value(&object).unwrap_or_default();
                    diff_lines = diff_json_values("", &current, &result);
                    let mut kept = Vec::new();
                    match &partial_changes {
                        Some(changes) => {
                            find_kept_nulls("", "", changes, &current, &result, &mut kept)
                        }
                        None => find_kept_fields("", &current, &asked, &result, &mut kept),
                    }
                    impact_lines.extend(kept_fields_note(&kept));
                    is_noop = diff_lines.is_empty();
                    keeps_all = is_noop && !asked_lines.is_empty();
                    let verb = if partial { "change" } else { "apply" };
                    (result, Ok(format!("Server-side dry-run {verb} passed.")))
                }
                Err(e) => {
                    diff_lines = asked_lines;
                    (asked.clone(), Err(KubeError::from_kube(e)))
                }
            };
            security_warnings = lint_k8s_security_risks(&req.target.kind, Some(&current), &result);
            after = Some(if keeps_all { asked } else { result });
            outcome
        }
        MutationKind::RolloutUndo => {
            summary = format!("Rollout undo {} '{}'", req.target.kind, req.target.name);
            impact_lines.push(
                "Rollout undo requires selecting a target ReplicaSet revision and is not yet enabled."
                    .into(),
            );
            Err(KubeError::InvalidInput(
                "Rollout undo revision selection is not yet implemented.".into(),
            ))
        }
    };

    let may_write = rbac_verdict.is_allowed();
    let change_rejected = matches!(&dry_run_result, Err(e) if e.rejects_change(may_write));
    let (dry_run_passed, dry_run_message) = match dry_run_result {
        Ok(msg) => (true, msg),
        Err(e)
            if req.mutation_kind == MutationKind::PatchYaml
                && e.to_string().contains("object has been modified") =>
        {
            let message = "The object changed while this preview was made. Refresh the preview.";
            (false, message.to_string())
        }
        // The YAML carries the version it was loaded at, so refreshing the preview cannot fix this
        Err(e) if e.to_string().contains("object has been modified") => (
            false,
            format!(
                "The object changed after this YAML was loaded. Close this preview, refresh the resource and redo the edit. ({e})"
            ),
        ),
        Err(e) => (false, e.to_string()),
    };

    let requires_typed_confirmation = req
        .mutation_kind
        .requires_typed_confirmation(&req.target.kind, req.desired_replicas)
        || !security_warnings.is_empty();

    let blocked_reason = if keeps_all {
        Some(
            "The cluster would leave the object as it is, so there is nothing to apply."
                .to_string(),
        )
    } else if is_noop {
        Some("No-op change: target already matches requested state.".to_string())
    } else if !write_mode_active {
        Some(
            "Read-Only mode is active. Switch to Write Mode for this context to apply changes."
                .to_string(),
        )
    } else if let RbacVerdict::Denied { ref reason } = rbac_verdict {
        Some(format!("RBAC denied by API server: {reason}"))
    } else if !dry_run_passed {
        Some(format!("Server-side dry-run failed: {dry_run_message}"))
    } else {
        None
    };

    let (gitops_owner, git_patch) = live.map_or((None, None), |object| {
        let object_summary = summarize(&req.target, &object);
        let live = serde_json::to_value(&object).unwrap_or_default();
        let patch = build_git_patch(&live, after.as_ref(), &object_summary, req, &summary, &now);
        (object_summary.gitops_owner(), patch.ok())
    });
    let git_patch = git_patch.filter(|_| !is_noop || keeps_all).map(|patch| {
        if change_rejected {
            with_rejection(patch)
        } else {
            patch
        }
    });

    Ok(ActionPreview {
        preview_id: Uuid::new_v4().to_string(),
        context_id: req.context_id.clone(),
        target,
        mutation_kind: req.mutation_kind,
        summary,
        impact_lines,
        diff_lines,
        security_warnings,
        dry_run_passed,
        dry_run_message,
        rbac_verdict,
        write_mode_active,
        is_noop,
        requires_typed_confirmation,
        can_execute: blocked_reason.is_none(),
        blocked_reason,
        gitops_owner,
        git_patch,
    })
}

pub async fn execute_mutation(
    client: &Client,
    req: &MutationRequest,
    namespaced: bool,
) -> Result<ActionExecutionResult, KubeError> {
    let api = target_api(client, &req.target, namespaced);

    let updated_rv = match req.mutation_kind {
        MutationKind::Scale => {
            let desired = req.desired_replicas.unwrap_or(1).max(0);
            let mut patch = json!({ "spec": { "replicas": desired } });
            if let Some(rv) = &req.target.resource_version {
                patch["metadata"] = json!({ "resourceVersion": rv });
            }
            let res = api
                .patch(
                    &req.target.name,
                    &PatchParams::default(),
                    &Patch::Merge(&patch),
                )
                .await
                .map_err(KubeError::from_kube)?;
            res.metadata.resource_version
        }
        MutationKind::Restart => {
            let now = Utc::now().to_rfc3339();
            let patch = json!({
                "spec": {
                    "template": {
                        "metadata": {
                            "annotations": {
                                "kubectl.kubernetes.io/restartedAt": now
                            }
                        }
                    }
                }
            });
            let res = api
                .patch(
                    &req.target.name,
                    &PatchParams::default(),
                    &Patch::Merge(&patch),
                )
                .await
                .map_err(KubeError::from_kube)?;
            res.metadata.resource_version
        }
        MutationKind::SuspendCronJob | MutationKind::ResumeCronJob => {
            let suspend = req.mutation_kind == MutationKind::SuspendCronJob;
            let patch = json!({ "spec": { "suspend": suspend } });
            let res = api
                .patch(
                    &req.target.name,
                    &PatchParams::default(),
                    &Patch::Merge(&patch),
                )
                .await
                .map_err(KubeError::from_kube)?;
            res.metadata.resource_version
        }
        MutationKind::Delete => {
            let params = DeleteParams {
                preconditions: Some(Preconditions {
                    uid: Some(req.target.uid.clone()).filter(|uid| !uid.is_empty()),
                    resource_version: None,
                }),
                ..delete_params()
            };
            api.delete(&req.target.name, &params)
                .await
                .map_err(KubeError::from_kube)?;
            None
        }
        MutationKind::PatchConfigMap => {
            let new_data = req.config_map_data.clone().unwrap_or_default();
            let current_obj = api
                .get(&req.target.name)
                .await
                .map_err(KubeError::from_kube)?;
            let mut data_patch = serde_json::Map::new();
            if let Some(existing) = current_obj.data.get("data").and_then(Value::as_object) {
                for key in existing.keys() {
                    if !new_data.contains_key(key) {
                        data_patch.insert(key.clone(), Value::Null);
                    }
                }
            }
            for (k, v) in new_data {
                data_patch.insert(k, Value::String(v));
            }
            let mut patch = json!({ "data": Value::Object(data_patch) });
            if let Some(rv) = &req.target.resource_version {
                patch["metadata"] = json!({ "resourceVersion": rv });
            }
            let res = api
                .patch(
                    &req.target.name,
                    &PatchParams::default(),
                    &Patch::Merge(&patch),
                )
                .await
                .map_err(KubeError::from_kube)?;
            res.metadata.resource_version
        }
        MutationKind::ApplyYaml => {
            let parsed = parse_yaml_of(req, namespaced)?;
            let current_obj = api
                .get(&req.target.name)
                .await
                .map_err(KubeError::from_kube)?;
            let res = api
                .patch(
                    &req.target.name,
                    &PatchParams::apply(apply_manager(&current_obj)),
                    &Patch::Apply(&parsed),
                )
                .await
                .map_err(KubeError::from_kube)?;
            res.metadata.resource_version
        }
        MutationKind::PatchYaml => {
            let changes = partial_change(&parse_yaml_of(req, namespaced)?, &req.target);
            let res = patch_fields(&api, &req.target.name, &changes, false)
                .await
                .map_err(KubeError::from_kube)?;
            res.metadata.resource_version
        }
        MutationKind::CreateYaml => {
            let object = without_server_fields(&parse_yaml_of(req, namespaced)?);
            let res = create_object(client, &api, &object, false)
                .await
                .map_err(KubeError::from_kube)?;
            res.metadata.resource_version
        }
        MutationKind::RolloutUndo => {
            return Err(KubeError::InvalidInput(
                "Rollout undo requires selecting a specific ReplicaSet revision.".into(),
            ));
        }
    };

    let action_label = match req.mutation_kind {
        MutationKind::Scale => format!(
            "Scaled {} '{}' to {} replicas",
            req.target.kind,
            req.target.name,
            req.desired_replicas.unwrap_or(1).max(0)
        ),
        MutationKind::Restart => format!("Restarted {} '{}'", req.target.kind, req.target.name),
        MutationKind::Delete => format!("Deleted {} '{}'", req.target.kind, req.target.name),
        MutationKind::PatchConfigMap => format!("Updated ConfigMap '{}'", req.target.name),
        MutationKind::ApplyYaml => {
            format!("Applied YAML to {} '{}'", req.target.kind, req.target.name)
        }
        MutationKind::PatchYaml => {
            format!(
                "Changed {} '{}' with YAML",
                req.target.kind, req.target.name
            )
        }
        MutationKind::CreateYaml => {
            format!(
                "Created {} '{}' from YAML",
                req.target.kind, req.target.name
            )
        }
        MutationKind::SuspendCronJob => format!("Suspended CronJob '{}'", req.target.name),
        MutationKind::ResumeCronJob => format!("Resumed CronJob '{}'", req.target.name),
        MutationKind::RolloutUndo => {
            format!("Rolled back {} '{}'", req.target.kind, req.target.name)
        }
    };

    Ok(ActionExecutionResult {
        activity_id: Uuid::new_v4().to_string(),
        correlation_id: Uuid::new_v4().to_string(),
        succeeded: true,
        message: action_label,
        error: None,
        updated_resource_version: updated_rv,
    })
}

fn parse_yaml_of(req: &MutationRequest, namespaced: bool) -> Result<Value, KubeError> {
    let yaml = req
        .yaml_content
        .as_deref()
        .ok_or_else(|| KubeError::InvalidInput("YAML payload is required".into()))?;
    let parsed = parse_single_yaml_document(yaml)?;
    validate_manifest_target_identity(&parsed, &req.target, namespaced)?;
    Ok(parsed)
}

/// The AI only sees placeholders for hidden values. They must not replace the real ones.
pub fn refuse_placeholders(yaml: &Value) -> Result<(), KubeError> {
    fn find(path: &str, value: &Value) -> Option<String> {
        // Without quotes, YAML reads the brackets of a placeholder as a list
        let unquoted = |item: &Value| {
            let text = item.as_str().map(|text| format!("[{text}]"));
            text.is_some_and(|text| wackops_diagnostics::has_placeholder(&text))
        };
        match value {
            Value::Array(items) if items.iter().any(unquoted) => Some(path.to_string()),
            Value::String(text) => {
                wackops_diagnostics::has_placeholder(text).then(|| path.to_string())
            }
            Value::Array(items) => {
                let mut items = items.iter().enumerate();
                items.find_map(|(i, item)| find(&format!("{path}[{i}]"), item))
            }
            Value::Object(fields) => {
                let mut fields = fields.iter();
                fields.find_map(|(key, field)| find(&join_path(path, key), field))
            }
            _ => None,
        }
    }
    find("", yaml).map_or(Ok(()), |path| {
        Err(KubeError::InvalidInput(format!(
            "{path} has a placeholder instead of the real value, because WackOps hides it from the AI. Ask for a draft without this field, or make the change yourself."
        )))
    })
}

/// The fields that a partial YAML changes, for the version of the object in `target`.
pub fn partial_change(yaml: &Value, target: &ResourceRef) -> Value {
    let mut change = without_server_fields(yaml);
    if let Some(version) = &target.resource_version {
        change["metadata"]["resourceVersion"] = json!(version);
    }
    change
}

/// Creates an object. Unlike `Api::create`, it fails if the object has unknown fields, which the
/// cluster would drop without an error.
async fn create_object(
    client: &Client,
    api: &Api<DynamicObject>,
    object: &Value,
    dry_run: bool,
) -> Result<DynamicObject, kube::Error> {
    let url = format!(
        "{}?fieldValidation=Strict&fieldManager={FIELD_MANAGER}{}",
        api.resource_url(),
        if dry_run { "&dryRun=All" } else { "" }
    );
    let body = serde_json::to_vec(object).map_err(kube::Error::SerdeError)?;
    let request = http::Request::post(url)
        .header(http::header::CONTENT_TYPE, "application/json")
        .body(body)
        .map_err(kube::Error::HttpError)?;
    client.request(request).await
}

/// Changes only the fields in `changes`, and fails if one is unknown. Built-in kinds merge lists like the containers by name.
/// Custom resources cannot do that, so there a list replaces the whole one.
async fn patch_fields(
    api: &Api<DynamicObject>,
    name: &str,
    changes: &Value,
    dry_run: bool,
) -> Result<DynamicObject, kube::Error> {
    let params = PatchParams {
        dry_run,
        field_manager: Some(FIELD_MANAGER.into()),
        field_validation: Some(ValidationDirective::Strict),
        ..Default::default()
    };
    match api.patch(name, &params, &Patch::Strategic(changes)).await {
        Err(kube::Error::Api(status)) if status.code == 415 => {
            api.patch(name, &params, &Patch::Merge(changes)).await
        }
        result => result,
    }
}

/// What tells the entries of a list apart when the cluster merges a partial change. Without it, the
/// new list replaces the old one.
fn merge_key(field: &str, old: &[Value], new: &[Value]) -> Option<&'static str> {
    let keys: &[&str] = match field {
        "ports" => &["containerPort", "port"],
        "volumeMounts" => &["mountPath"],
        "volumeDevices" => &["devicePath"],
        "hostAliases" => &["ip"],
        "topologySpreadConstraints" => &["topologyKey"],
        "subjects" => &[],
        _ => &["name"],
    };
    let in_all = |key: &&&str| old.iter().chain(new).all(|entry| !entry[**key].is_null());
    keys.iter().find(in_all).copied()
}

/// About what `patch_fields` makes of the object, for when the cluster does not say.
pub fn merge_partial(live: &Value, changes: &Value) -> Value {
    merge_field("", live, changes)
}

fn merge_field(field: &str, live: &Value, changes: &Value) -> Value {
    match (live, changes) {
        (_, Value::Object(changes)) => {
            let mut merged = live.as_object().cloned().unwrap_or_default();
            for (key, change) in changes {
                if change.is_null() {
                    merged.remove(key);
                } else {
                    let old = merged.get(key).unwrap_or(&Value::Null);
                    merged.insert(key.clone(), merge_field(key, old, change));
                }
            }
            Value::Object(merged)
        }
        (Value::Array(old), Value::Array(new)) => {
            let Some(key) = merge_key(field, old, new) else {
                return changes.clone();
            };
            let mut merged = old.clone();
            for entry in new {
                match merged.iter_mut().find(|old| old[key] == entry[key]) {
                    Some(old) => *old = merge_field("", old, entry),
                    None => merged.push(merge_field("", &Value::Null, entry)),
                }
            }
            Value::Array(merged)
        }
        _ => changes.clone(),
    }
}

/// Names the fields that the YAML removes and that stay all the same.
fn kept_fields_note(kept: &[String]) -> Option<String> {
    const SHOWN: usize = 5;
    let more = match kept.len().saturating_sub(SHOWN) {
        0 => String::new(),
        more => format!(" and {more} more"),
    };
    (!kept.is_empty()).then(|| {
        format!(
            "The cluster keeps fields that this YAML removes, because something else sets them too or they have a default: {}{more}.",
            kept[..kept.len().min(SHOWN)].join(", ")
        )
    })
}

/// The entry of a list that has this value, if there is only one.
fn only_entry<'a>(list: &'a Value, key: &str, value: &Value) -> Option<&'a Value> {
    let mut same = list.as_array()?.iter().filter(|e| e[key] == *value);
    same.next().filter(|_| same.next().is_none())
}

/// Finds the fields that a partial YAML sets to null, and that stay as they are. What it leaves out
/// is not meant to change.
fn find_kept_nulls(
    path: &str,
    field: &str,
    changes: &Value,
    live: &Value,
    result: &Value,
    kept: &mut Vec<String>,
) {
    match changes {
        Value::Object(fields) => {
            for (key, change) in fields {
                let path = join_path(path, key);
                let (live, result) = (&live[key], &result[key]);
                if !change.is_null() {
                    find_kept_nulls(&path, key, change, live, result, kept);
                } else if !live.is_null() && live == result {
                    kept.push(path);
                }
            }
        }
        Value::Array(entries) => {
            let old = live.as_array().map_or(&[][..], Vec::as_slice);
            let Some(key) = merge_key(field, old, entries) else {
                return;
            };
            for entry in entries {
                let value = &entry[key];
                let find = |list| only_entry(list, key, value);
                if let Some((live, result)) = find(live).zip(find(result)) {
                    let name = value.as_str().map_or(value.to_string(), String::from);
                    let path = format!("{path}[{name}]");
                    find_kept_nulls(&path, "", entry, live, result, kept);
                }
            }
        }
        _ => {}
    }
}

/// Finds list entries by name, because their position changes if one is removed.
fn find_kept_fields(
    path: &str,
    live: &Value,
    asked: &Value,
    result: &Value,
    kept: &mut Vec<String>,
) {
    let mut compare = |path: String,
                       live: &Value,
                       asked: Option<&Value>,
                       result: Option<&Value>| match (asked, result) {
        _ if is_ignored_k8s_diff_field(&path) => {}
        (None, Some(result)) if result == live => kept.push(path),
        (asked, Some(result)) => {
            let asked = asked.unwrap_or(&Value::Null);
            find_kept_fields(&path, live, asked, result, kept);
        }
        (_, None) => {}
    };
    match live {
        Value::Object(fields) => {
            for (key, field) in fields {
                compare(join_path(path, key), field, asked.get(key), result.get(key));
            }
        }
        Value::Array(entries) => {
            for (i, entry) in entries.iter().enumerate() {
                // A volume can be mounted twice, and then its name does not tell which one it is
                let name = entry["name"].as_str();
                let is_unique = |list: &Value, name: &str| {
                    let same =
                        |list: &Vec<Value>| list.iter().filter(|e| e["name"] == name).count();
                    list.as_array().map_or(0, same) < 2
                };
                let name = name.filter(|n| [live, asked, result].iter().all(|l| is_unique(l, n)));
                let same = |list: &Value| -> Option<Value> {
                    let mut list = list.as_array()?.iter();
                    list.find(|other| match name {
                        Some(name) => other["name"] == name,
                        None => *other == entry,
                    })
                    .cloned()
                };
                let path = match name {
                    Some(name) => format!("{path}[{name}]"),
                    None => format!("{path}[{i}]"),
                };
                compare(path, entry, same(asked).as_ref(), same(result).as_ref());
            }
        }
        _ => {}
    }
}

pub fn parse_single_yaml_document(yaml_str: &str) -> Result<Value, KubeError> {
    use serde::Deserialize;
    let mut docs = Vec::new();
    for de in serde_yaml_ng::Deserializer::from_str(yaml_str) {
        let val = Value::deserialize(de)
            .map_err(|e| KubeError::InvalidInput(format!("Invalid YAML syntax: {e}")))?;
        if !val.is_null() {
            docs.push(val);
        }
    }
    if docs.is_empty() {
        return Err(KubeError::InvalidInput("YAML payload is empty.".into()));
    }
    if docs.len() > 1 {
        return Err(KubeError::InvalidInput(
            "Multi-document YAML ('---') is rejected. Apply or create one Kubernetes resource at a time."
                .into(),
        ));
    }
    let doc = docs.into_iter().next().unwrap();
    if !doc.is_object() {
        return Err(KubeError::InvalidInput(
            "Kubernetes manifest root must be a YAML mapping/object.".into(),
        ));
    }
    Ok(doc)
}

pub fn validate_manifest_target_identity(
    parsed: &Value,
    target: &ResourceRef,
    namespaced: bool,
) -> Result<(), KubeError> {
    let api_version = parsed
        .get("apiVersion")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    let kind = parsed
        .get("kind")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    let name = parsed
        .pointer("/metadata/name")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    let yaml_ns = parsed
        .pointer("/metadata/namespace")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());

    if api_version.is_empty() || api_version != target.api_version {
        return Err(KubeError::InvalidInput(format!(
            "Manifest apiVersion '{api_version}' does not match target '{}'.",
            target.api_version
        )));
    }
    if kind.is_empty() || kind != target.kind {
        return Err(KubeError::InvalidInput(format!(
            "Manifest kind '{kind}' does not match target '{}'.",
            target.kind
        )));
    }
    if name.is_empty() || name != target.name {
        return Err(KubeError::InvalidInput(format!(
            "Manifest metadata.name '{name}' does not match target '{}'.",
            target.name
        )));
    }
    if namespaced {
        if let Some(expected_ns) = target.namespace.as_deref()
            && let Some(actual_ns) = yaml_ns
            && actual_ns != expected_ns
        {
            return Err(KubeError::InvalidInput(format!(
                "Manifest metadata.namespace '{actual_ns}' does not match target namespace '{expected_ns}'."
            )));
        }
    } else if let Some(actual_ns) = yaml_ns {
        return Err(KubeError::InvalidInput(format!(
            "Cluster-scoped target '{}' cannot declare metadata.namespace '{actual_ns}'.",
            target.kind
        )));
    }
    Ok(())
}

fn format_diff_scalar(val: &Value) -> String {
    let raw = match val {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    let safe = wackops_diagnostics::redact_text(&raw);
    if safe.chars().count() > 140 {
        let truncated: String = safe.chars().take(137).collect();
        format!("{truncated}...")
    } else {
        safe
    }
}

fn is_ignored_k8s_diff_field(path: &str) -> bool {
    matches!(
        path,
        "status"
            | "metadata.managedFields"
            | "metadata.resourceVersion"
            | "metadata.uid"
            | "metadata.generation"
            | "metadata.creationTimestamp"
            | "metadata.selfLink"
    )
}

const FIELD_MANAGER: &str = "wackops";
/// Used before the product was renamed.
const LEGACY_FIELD_MANAGER: &str = "isakoso";

/// Objects that were applied before the rename keep their manager. Under a new name, editing the
/// same fields would be a conflict, and fields left out of the YAML would stay in the cluster.
fn apply_manager(current: &DynamicObject) -> &'static str {
    let applied_before_rename = current.metadata.managed_fields.iter().flatten().any(|f| {
        f.manager.as_deref() == Some(LEGACY_FIELD_MANAGER)
            && f.operation.as_deref() == Some("Apply")
    });
    if applied_before_rename {
        LEGACY_FIELD_MANAGER
    } else {
        FIELD_MANAGER
    }
}

/// Secret fields whose values are safe to show in a diff. All others are masked.
const VISIBLE_SECRET_DIFF_FIELDS: [&str; 7] = [
    "apiVersion",
    "kind",
    "type",
    "immutable",
    "metadata.name",
    "metadata.namespace",
    "metadata.labels",
];

/// Computes a deterministic recursive field-level diff between two JSON/YAML Kubernetes manifests.
/// Changed Secret fields are listed by path, with their values masked.
pub fn diff_json_values(prefix: &str, old: &Value, new: &Value) -> Vec<SemanticDiffLine> {
    let mut out = Vec::new();
    if is_secret_manifest(old) || is_secret_manifest(new) {
        diff_json_inner(
            prefix,
            &with_secret_maps(old),
            &with_secret_maps(new),
            &mut out,
        );
        out.iter_mut().for_each(mask_secret_diff_line);
    } else {
        diff_json_inner(prefix, old, new, &mut out);
    }
    out
}

fn is_secret_manifest(obj: &Value) -> bool {
    obj["kind"]
        .as_str()
        .is_some_and(|kind| kind.trim().eq_ignore_ascii_case("Secret"))
}

/// Adds missing maps as empty ones, so the diff names each added or removed key
/// instead of collapsing the whole map into one masked line.
fn with_secret_maps(obj: &Value) -> Value {
    let mut obj = obj.clone();
    if let Some(root) = obj.as_object_mut() {
        for field in ["data", "stringData", "metadata"] {
            root.entry(field).or_insert_with(|| json!({}));
        }
        if let Some(meta) = root["metadata"].as_object_mut() {
            for field in ["labels", "annotations"] {
                meta.entry(field).or_insert_with(|| json!({}));
            }
        }
    }
    obj
}

fn mask_secret_diff_line(line: &mut SemanticDiffLine) {
    const MASK: &str = "<MASKED>";
    let path = &line.path;
    if VISIBLE_SECRET_DIFF_FIELDS.iter().any(|field| {
        path.strip_prefix(field)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
    }) {
        return;
    }
    line.display = match (&line.old_value, &line.new_value) {
        (Some(_), Some(_)) => format!("~ {path}: {MASK} -> {MASK}"),
        (Some(_), None) => format!("- {path} = {MASK}"),
        _ => format!("+ {path} = {MASK}"),
    };
    for value in [&mut line.old_value, &mut line.new_value] {
        if value.is_some() {
            *value = Some(MASK.to_string());
        }
    }
}

fn join_path(prefix: &str, seg: &str) -> String {
    if prefix.is_empty() {
        seg.to_string()
    } else {
        format!("{prefix}.{seg}")
    }
}

fn diff_json_inner(prefix: &str, old: &Value, new: &Value, out: &mut Vec<SemanticDiffLine>) {
    if is_ignored_k8s_diff_field(prefix) || old == new {
        return;
    }
    match (old, new) {
        (Value::Object(om), Value::Object(nm)) => {
            let mut keys: Vec<&String> = om.keys().chain(nm.keys()).collect();
            keys.sort();
            keys.dedup();
            for k in keys {
                let path = join_path(prefix, k);
                if is_ignored_k8s_diff_field(&path) {
                    continue;
                }
                match (om.get(k), nm.get(k)) {
                    (Some(ov), Some(nv)) => diff_json_inner(&path, ov, nv, out),
                    (Some(ov), None) => {
                        let s = format_diff_scalar(ov);
                        out.push(SemanticDiffLine {
                            kind: DiffLineKind::Removed,
                            path: path.clone(),
                            old_value: Some(s.clone()),
                            new_value: None,
                            display: format!("- {path} = {s}"),
                        });
                    }
                    (None, Some(nv)) => {
                        let s = format_diff_scalar(nv);
                        out.push(SemanticDiffLine {
                            kind: DiffLineKind::Added,
                            path: path.clone(),
                            old_value: None,
                            new_value: Some(s.clone()),
                            display: format!("+ {path} = {s}"),
                        });
                    }
                    (None, None) => {}
                }
            }
        }
        (Value::Array(oa), Value::Array(na)) => {
            let max_len = oa.len().max(na.len());
            for i in 0..max_len {
                let path = format!("{prefix}[{i}]");
                match (oa.get(i), na.get(i)) {
                    (Some(ov), Some(nv)) => diff_json_inner(&path, ov, nv, out),
                    (Some(ov), None) => {
                        let s = format_diff_scalar(ov);
                        out.push(SemanticDiffLine {
                            kind: DiffLineKind::Removed,
                            path: path.clone(),
                            old_value: Some(s.clone()),
                            new_value: None,
                            display: format!("- {path} = {s}"),
                        });
                    }
                    (None, Some(nv)) => {
                        let s = format_diff_scalar(nv);
                        out.push(SemanticDiffLine {
                            kind: DiffLineKind::Added,
                            path: path.clone(),
                            old_value: None,
                            new_value: Some(s.clone()),
                            display: format!("+ {path} = {s}"),
                        });
                    }
                    (None, None) => {}
                }
            }
        }
        (Value::Null, nv) => {
            let s = format_diff_scalar(nv);
            out.push(SemanticDiffLine {
                kind: DiffLineKind::Added,
                path: prefix.to_string(),
                old_value: None,
                new_value: Some(s.clone()),
                display: format!("+ {prefix} = {s}"),
            });
        }
        (ov, Value::Null) => {
            let s = format_diff_scalar(ov);
            out.push(SemanticDiffLine {
                kind: DiffLineKind::Removed,
                path: prefix.to_string(),
                old_value: Some(s.clone()),
                new_value: None,
                display: format!("- {prefix} = {s}"),
            });
        }
        (ov, nv) => {
            let os = format_diff_scalar(ov);
            let ns = format_diff_scalar(nv);
            out.push(SemanticDiffLine {
                kind: DiffLineKind::Modified,
                path: prefix.to_string(),
                old_value: Some(os.clone()),
                new_value: Some(ns.clone()),
                display: format!("~ {prefix}: {os} -> {ns}"),
            });
        }
    }
}

fn pod_spec_from_manifest(obj: &Value) -> Option<&Value> {
    obj.pointer("/spec/template/spec")
        .or_else(|| obj.pointer("/spec/jobTemplate/spec/template/spec"))
        .or_else(|| {
            if obj.get("kind").and_then(Value::as_str) == Some("Pod") {
                obj.get("spec")
            } else {
                None
            }
        })
}

/// Deterministic Rust Kubernetes security risk linter for `ApplyYaml` / `CreateYaml`.
/// Any emitted warning forces typed resource-name confirmation in `MutationPreviewDialog`.
pub fn lint_k8s_security_risks(
    kind: &str,
    old_obj: Option<&Value>,
    new_obj: &Value,
) -> Vec<String> {
    let mut warnings = Vec::new();

    if matches!(
        kind,
        "Role"
            | "ClusterRole"
            | "RoleBinding"
            | "ClusterRoleBinding"
            | "ValidatingWebhookConfiguration"
            | "MutatingWebhookConfiguration"
            | "Secret"
    ) {
        warnings.push(format!(
            "High-sensitivity {kind} modification: review privileges and blast radius carefully."
        ));
    }

    if kind == "NetworkPolicy" {
        let ingress_wildcard = new_obj
            .pointer("/spec/ingress")
            .and_then(Value::as_array)
            .is_some_and(|arr| {
                arr.iter()
                    .any(|r| r.as_object().is_some_and(|m| m.is_empty()))
            });
        let egress_wildcard = new_obj
            .pointer("/spec/egress")
            .and_then(Value::as_array)
            .is_some_and(|arr| {
                arr.iter()
                    .any(|r| r.as_object().is_some_and(|m| m.is_empty()))
            });
        if ingress_wildcard {
            warnings.push(
                "NetworkPolicy allows unrestricted ingress traffic (empty ingress rule '{}')."
                    .into(),
            );
        }
        if egress_wildcard {
            warnings.push(
                "NetworkPolicy allows unrestricted egress traffic (empty egress rule '{}').".into(),
            );
        }
        if let Some(old) = old_obj {
            let old_types = old
                .pointer("/spec/policyTypes")
                .and_then(Value::as_array)
                .map(|a| a.len())
                .unwrap_or(0);
            let new_types = new_obj
                .pointer("/spec/policyTypes")
                .and_then(Value::as_array)
                .map(|a| a.len())
                .unwrap_or(0);
            if new_types < old_types {
                warnings.push(
                    "NetworkPolicy removes one or more spec.policyTypes restrictions.".into(),
                );
            }
        }
    }

    if let Some(pod_spec) = pod_spec_from_manifest(new_obj) {
        for flag in ["hostNetwork", "hostPID", "hostIPC"] {
            if pod_spec.get(flag).and_then(Value::as_bool) == Some(true) {
                warnings.push(format!(
                    "Pod spec enables {flag}: true (breaks host namespace isolation)."
                ));
            }
        }
        if let Some(vols) = pod_spec.get("volumes").and_then(Value::as_array) {
            for v in vols {
                if v.get("hostPath").is_some() {
                    let vname = v.get("name").and_then(Value::as_str).unwrap_or("unnamed");
                    warnings.push(format!(
                        "Volume '{vname}' mounts a hostPath directory from the node filesystem."
                    ));
                }
            }
        }
        if pod_spec
            .pointer("/securityContext/runAsUser")
            .and_then(Value::as_i64)
            == Some(0)
        {
            warnings.push("Pod securityContext sets runAsUser: 0 (root).".into());
        }

        let old_pod_spec = old_obj.and_then(pod_spec_from_manifest);
        for list_field in ["containers", "initContainers", "ephemeralContainers"] {
            let Some(containers) = pod_spec.get(list_field).and_then(Value::as_array) else {
                continue;
            };
            let old_containers = old_pod_spec
                .and_then(|s| s.get(list_field))
                .and_then(Value::as_array);

            for c in containers {
                let cname = c.get("name").and_then(Value::as_str).unwrap_or("container");
                if let Some(sc) = c.get("securityContext") {
                    if sc.get("privileged").and_then(Value::as_bool) == Some(true) {
                        warnings.push(format!(
                            "Container '{cname}' sets securityContext.privileged: true."
                        ));
                    }
                    if sc.get("allowPrivilegeEscalation").and_then(Value::as_bool) == Some(true) {
                        warnings.push(format!(
                            "Container '{cname}' sets allowPrivilegeEscalation: true."
                        ));
                    }
                    if sc.get("runAsUser").and_then(Value::as_i64) == Some(0) {
                        warnings.push(format!(
                            "Container '{cname}' sets securityContext.runAsUser: 0 (root)."
                        ));
                    }
                    if let Some(caps) = sc.pointer("/capabilities/add").and_then(Value::as_array) {
                        for cap in caps.iter().filter_map(Value::as_str) {
                            let upper = cap.to_ascii_uppercase();
                            if matches!(
                                upper.as_str(),
                                "ALL"
                                    | "SYS_ADMIN"
                                    | "NET_ADMIN"
                                    | "SYS_PTRACE"
                                    | "DAC_OVERRIDE"
                                    | "SYS_MODULE"
                            ) {
                                warnings.push(format!(
                                    "Container '{cname}' adds dangerous Linux capability '{upper}'."
                                ));
                            }
                        }
                    }
                }

                if let Some(old_arr) = old_containers
                    && let Some(old_c) = old_arr
                        .iter()
                        .find(|oc| oc.get("name").and_then(Value::as_str) == Some(cname))
                {
                    if c.get("image") != old_c.get("image") {
                        warnings.push(format!(
                            "Container '{cname}' changes image reference (verify image provenance and digest)."
                        ));
                    }
                    if c.get("command") != old_c.get("command")
                        || c.get("args") != old_c.get("args")
                    {
                        warnings.push(format!(
                            "Container '{cname}' modifies command or args (verify execution intent)."
                        ));
                    }
                }
            }
        }
    }

    warnings.sort();
    warnings.dedup();
    warnings
}

pub fn diff_string_maps(
    prefix: &str,
    old_map: &BTreeMap<String, String>,
    new_map: &BTreeMap<String, String>,
) -> Vec<SemanticDiffLine> {
    let mut lines = Vec::new();
    for (k, old_v) in old_map {
        match new_map.get(k) {
            None => lines.push(SemanticDiffLine {
                kind: DiffLineKind::Removed,
                path: format!("{prefix}.{k}"),
                old_value: Some(old_v.clone()),
                new_value: None,
                display: format!("- {prefix}.{k} = {old_v}"),
            }),
            Some(new_v) if new_v != old_v => lines.push(SemanticDiffLine {
                kind: DiffLineKind::Modified,
                path: format!("{prefix}.{k}"),
                old_value: Some(old_v.clone()),
                new_value: Some(new_v.clone()),
                display: format!("~ {prefix}.{k}: {old_v} -> {new_v}"),
            }),
            _ => {}
        }
    }
    for (k, new_v) in new_map {
        if !old_map.contains_key(k) {
            lines.push(SemanticDiffLine {
                kind: DiffLineKind::Added,
                path: format!("{prefix}.{k}"),
                old_value: None,
                new_value: Some(new_v.clone()),
                display: format!("+ {prefix}.{k} = {new_v}"),
            });
        }
    }
    lines
}

pub fn split_api_version(api_version: &str) -> (String, String) {
    match api_version.split_once('/') {
        Some((g, v)) => (g.to_string(), v.to_string()),
        None => (String::new(), api_version.to_string()),
    }
}

pub fn standard_descriptors() -> Vec<ApiResourceDescriptor> {
    let defs: &[(&str, &str, &str, &str, bool, &str)] = &[
        ("", "v1", "Node", "nodes", false, "Cluster"),
        ("", "v1", "Namespace", "namespaces", false, "Cluster"),
        ("", "v1", "Pod", "pods", true, "Workloads"),
        ("apps", "v1", "Deployment", "deployments", true, "Workloads"),
        ("apps", "v1", "ReplicaSet", "replicasets", true, "Workloads"),
        (
            "apps",
            "v1",
            "StatefulSet",
            "statefulsets",
            true,
            "Workloads",
        ),
        ("apps", "v1", "DaemonSet", "daemonsets", true, "Workloads"),
        ("batch", "v1", "Job", "jobs", true, "Workloads"),
        ("batch", "v1", "CronJob", "cronjobs", true, "Workloads"),
        ("", "v1", "Service", "services", true, "Network"),
        (
            "networking.k8s.io",
            "v1",
            "Ingress",
            "ingresses",
            true,
            "Network",
        ),
        (
            "networking.k8s.io",
            "v1",
            "NetworkPolicy",
            "networkpolicies",
            true,
            "Network",
        ),
        ("", "v1", "ConfigMap", "configmaps", true, "Configuration"),
        ("", "v1", "Secret", "secrets", true, "Configuration"),
        (
            "",
            "v1",
            "PersistentVolumeClaim",
            "persistentvolumeclaims",
            true,
            "Storage",
        ),
        (
            "",
            "v1",
            "PersistentVolume",
            "persistentvolumes",
            false,
            "Storage",
        ),
        (
            "storage.k8s.io",
            "v1",
            "StorageClass",
            "storageclasses",
            false,
            "Storage",
        ),
        (
            "",
            "v1",
            "ServiceAccount",
            "serviceaccounts",
            true,
            "Access",
        ),
        (
            "rbac.authorization.k8s.io",
            "v1",
            "Role",
            "roles",
            true,
            "Access",
        ),
        (
            "rbac.authorization.k8s.io",
            "v1",
            "ClusterRole",
            "clusterroles",
            false,
            "Access",
        ),
        (
            "rbac.authorization.k8s.io",
            "v1",
            "RoleBinding",
            "rolebindings",
            true,
            "Access",
        ),
        (
            "rbac.authorization.k8s.io",
            "v1",
            "ClusterRoleBinding",
            "clusterrolebindings",
            false,
            "Access",
        ),
        ("", "v1", "Event", "events", true, "Observe"),
    ];
    defs.iter()
        .map(|(g, v, kind, plural, ns, cat)| ApiResourceDescriptor {
            group: (*g).to_string(),
            version: (*v).to_string(),
            api_version: if g.is_empty() {
                (*v).to_string()
            } else {
                format!("{g}/{v}")
            },
            kind: (*kind).to_string(),
            plural: (*plural).to_string(),
            namespaced: *ns,
            verbs: vec![
                "get".into(),
                "list".into(),
                "watch".into(),
                "create".into(),
                "update".into(),
                "patch".into(),
                "delete".into(),
            ],
            is_crd: false,
            category: (*cat).to_string(),
            printer_columns: Vec::new(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_events_keep_the_time_they_were_last_seen() {
        let event = |value| event_to_summary(serde_json::from_value::<Event>(value).unwrap());
        let object = serde_json::json!({ "kind": "Pod", "name": "a", "namespace": "b" });
        let repeated = event(serde_json::json!({
            "metadata": {}, "involvedObject": object, "type": "Warning", "reason": "FailedScheduling",
            "firstTimestamp": null, "lastTimestamp": null, "eventTime": "2026-12-26T15:00:00.000000Z",
            "series": { "count": 9, "lastObservedTime": "2026-12-26T15:40:00.000000Z" }
        }));
        assert!(repeated.is_series);
        assert_eq!(repeated.count, 9);
        assert!(
            repeated
                .first_seen
                .unwrap()
                .starts_with("2026-12-26T15:00:00")
        );
        assert!(
            repeated
                .last_seen
                .unwrap()
                .starts_with("2026-12-26T15:40:00")
        );

        let classic = event(serde_json::json!({
            "metadata": {}, "involvedObject": object, "count": 2,
            "firstTimestamp": "2026-12-26T15:00:00Z", "lastTimestamp": "2026-12-26T15:10:00Z"
        }));
        assert!(!classic.is_series);
        assert_eq!(classic.count, 2);
        assert!(
            classic
                .last_seen
                .unwrap()
                .starts_with("2026-12-26T15:10:00")
        );
    }

    fn sample_ref(kind: &str, api_version: &str, ns: Option<&str>, name: &str) -> ResourceRef {
        ResourceRef {
            context_id: ContextId::new("ctx-1"),
            api_version: api_version.into(),
            kind: kind.into(),
            plural: "deployments".into(),
            namespace: ns.map(String::from),
            name: name.into(),
            uid: "uid-1".into(),
            resource_version: Some("10".into()),
        }
    }

    #[tokio::test]
    async fn kinds_that_exist_only_in_an_older_version_are_discovered() {
        let resource = |version: &str, plural: &str, kind: &str| {
            json!({
                "resource": plural,
                "responseKind": { "group": "serving.kserve.io", "version": version, "kind": kind },
                "scope": "Namespaced",
                "verbs": ["get", "list"]
            })
        };
        // The same versions and kinds as KServe 0.21. The preferred version comes first.
        let kserve = json!({
            "metadata": { "name": "serving.kserve.io" },
            "versions": [
                { "version": "v1beta1", "resources": [
                    resource("v1beta1", "inferenceservices", "InferenceService")
                ]},
                { "version": "v1alpha2", "resources": [
                    resource("v1alpha2", "llminferenceservices", "LLMInferenceService")
                ]},
                { "version": "v1alpha1", "resources": [
                    resource("v1alpha1", "inferenceservices", "InferenceService"),
                    resource("v1alpha1", "llminferenceservices", "LLMInferenceService"),
                    resource("v1alpha1", "servingruntimes", "ServingRuntime")
                ]}
            ]
        });
        let service = tower::service_fn(move |req: http::Request<kube::client::Body>| {
            let items = match req.uri().path() {
                "/apis" => vec![kserve.clone()],
                _ => Vec::new(),
            };
            let body = json!({
                "apiVersion": "apidiscovery.k8s.io/v2", "kind": "APIGroupDiscoveryList",
                "metadata": {}, "items": items
            });
            async move {
                Ok::<_, std::convert::Infallible>(http::Response::new(kube::client::Body::from(
                    body.to_string().into_bytes(),
                )))
            }
        });

        let found = discover_api_resources(&Client::new(service, "default"))
            .await
            .unwrap();
        let found: Vec<(&str, &str)> = found
            .iter()
            .map(|d| (d.kind.as_str(), d.version.as_str()))
            .collect();
        assert_eq!(
            found,
            [
                ("InferenceService", "v1beta1"),
                ("LLMInferenceService", "v1alpha2"),
                ("ServingRuntime", "v1alpha1"),
            ]
        );
    }

    #[tokio::test]
    async fn objects_applied_before_the_rename_keep_their_field_manager() {
        // Updates count as a separate manager even under the same name
        for (entry, expected) in [
            (
                json!({ "manager": "isakoso", "operation": "Apply" }),
                "isakoso",
            ),
            (
                json!({ "manager": "isakoso", "operation": "Update" }),
                "wackops",
            ),
            (
                json!({ "manager": "kubectl", "operation": "Apply" }),
                "wackops",
            ),
        ] {
            let live = json!({
                "apiVersion": "apps/v1",
                "kind": "Deployment",
                "metadata": { "name": "app", "namespace": "default", "managedFields": [entry] },
                "spec": { "replicas": 1 }
            });
            let patches = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
            let seen = patches.clone();
            let service = tower::service_fn(move |req: http::Request<kube::client::Body>| {
                if req.method() == http::Method::PATCH {
                    let query = req.uri().query().unwrap_or_default().to_string();
                    seen.lock().unwrap().push(query);
                }
                let body = kube::client::Body::from(live.to_string().into_bytes());
                async move { Ok::<_, std::convert::Infallible>(http::Response::new(body)) }
            });
            let client = Client::new(service, "default");
            let req = MutationRequest {
                context_id: ContextId::new("ctx-1"),
                target: sample_ref("Deployment", "apps/v1", Some("default"), "app"),
                mutation_kind: MutationKind::ApplyYaml,
                desired_replicas: None,
                yaml_content: Some(
                    "apiVersion: apps/v1\nkind: Deployment\nmetadata:\n  name: app\n  namespace: default\nspec:\n  replicas: 2\n"
                        .into(),
                ),
                config_map_data: None,
                target_revision: None,
                preview_id: None,
                ai_attribution: None,
            };
            preview_mutation(&client, &req, true, true).await.unwrap();
            execute_mutation(&client, &req, true).await.unwrap();
            let patches = patches.lock().unwrap();
            assert_eq!(patches.len(), 2, "{patches:?}");
            let manager = format!("fieldManager={expected}");
            assert!(patches.iter().all(|q| q.contains(&manager)), "{patches:?}");
        }
    }

    /// A write as the API server got it: method, query, content type and body.
    type Write = (String, String, String, Value);

    /// An API server with one object at most, which answers every write with `result`.
    fn server_with(
        live: Option<Value>,
        merges_lists: bool,
        result: Value,
    ) -> (Client, std::sync::Arc<std::sync::Mutex<Vec<Write>>>) {
        let writes = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = writes.clone();
        let service = tower::service_fn(move |req: http::Request<kube::client::Body>| {
            let (seen, live, result) = (seen.clone(), live.clone(), result.clone());
            async move {
                let (parts, body) = req.into_parts();
                let body: Value = serde_json::from_slice(&body.collect_bytes().await.unwrap())
                    .unwrap_or_default();
                let content_type = parts.headers.get("content-type");
                let content_type = content_type.map_or("", |t| t.to_str().unwrap()).to_string();
                let refusal = |code: u16, reason: &str| {
                    let status = json!({ "kind": "Status", "apiVersion": "v1", "metadata": {}, "status": "Failure", "code": code, "reason": reason, "message": reason });
                    (code, status)
                };
                let (code, answer) = if parts.uri.path().ends_with("selfsubjectaccessreviews") {
                    (
                        200,
                        json!({ "kind": "SelfSubjectAccessReview", "apiVersion": "authorization.k8s.io/v1", "metadata": {}, "spec": {}, "status": { "allowed": true } }),
                    )
                } else if parts.method == http::Method::GET {
                    live.map_or_else(|| refusal(404, "NotFound"), |object| (200, object))
                } else if content_type.contains("strategic") && !merges_lists {
                    refusal(415, "UnsupportedMediaType")
                } else {
                    let query = parts.uri.query().unwrap_or_default().to_string();
                    let write = (parts.method.to_string(), query, content_type, body);
                    seen.lock().unwrap().push(write);
                    let code = result["code"].as_u64().unwrap_or(200);
                    (code as u16, result)
                };
                let body = kube::client::Body::from(answer.to_string().into_bytes());
                let response = http::Response::builder().status(code).body(body).unwrap();
                Ok::<_, std::convert::Infallible>(response)
            }
        });
        (Client::new(service, "default"), writes)
    }

    fn live_deployment() -> Value {
        json!({
            "apiVersion": "apps/v1", "kind": "Deployment",
            "metadata": { "name": "app", "namespace": "default", "uid": "u-live", "resourceVersion": "41", "generation": 3 },
            "spec": {
                "replicas": 2,
                "template": { "spec": { "containers": [
                    { "name": "api", "image": "api:1", "env": [{ "name": "MODE", "value": "a" }] },
                    { "name": "proxy", "image": "proxy:1" }
                ] } }
            },
            "status": { "replicas": 2 }
        })
    }

    fn yaml_change(mutation_kind: MutationKind, yaml: &Value) -> MutationRequest {
        let text = |field: &str| yaml[field].as_str().unwrap();
        MutationRequest {
            context_id: ContextId::new("ctx-1"),
            target: sample_ref(text("kind"), text("apiVersion"), Some("default"), "app"),
            mutation_kind,
            desired_replicas: None,
            yaml_content: Some(serde_yaml_ng::to_string(yaml).unwrap()),
            config_map_data: None,
            target_revision: None,
            preview_id: None,
            ai_attribution: None,
        }
    }

    fn shown(preview: &ActionPreview) -> Vec<&str> {
        let lines = preview.diff_lines.iter();
        lines.map(|line| line.display.as_str()).collect()
    }

    #[tokio::test]
    async fn a_partial_yaml_changes_only_its_fields() {
        let partial = json!({
            "apiVersion": "apps/v1", "kind": "Deployment",
            "metadata": { "name": "app", "namespace": "default", "resourceVersion": "7", "uid": "u-made-up" },
            "spec": { "template": { "spec": { "containers": [{ "name": "api", "image": "api:2" }] } } },
            "status": { "replicas": 9 }
        });
        let mut changed = live_deployment();
        changed["spec"]["template"]["spec"]["containers"][0]["image"] = json!("api:2");
        changed["metadata"]["generation"] = json!(4);
        let (client, writes) = server_with(Some(live_deployment()), true, changed);
        let mut req = yaml_change(MutationKind::PatchYaml, &partial);

        let preview = preview_mutation(&client, &req, true, true).await.unwrap();
        let image = "spec.template.spec.containers[0].image";
        assert_eq!(shown(&preview), [format!("~ {image}: api:1 -> api:2")]);
        assert_eq!(preview.mutation_kind, MutationKind::PatchYaml);
        assert!(preview.can_execute, "{:?}", preview.blocked_reason);
        assert_eq!(preview.target.uid, "u-live");
        let patch = preview.git_patch.unwrap().json_patch;
        assert!(
            patch.contains("api:2") && !patch.contains("remove"),
            "{patch}"
        );

        req.target = preview.target;
        execute_mutation(&client, &req, true).await.unwrap();
        let writes = writes.lock().unwrap();
        let (dry_run, real) = (&writes[0], &writes[1]);
        assert!(dry_run.1.contains("dryRun=All") && !real.1.contains("dryRun"));
        for (method, query, content_type, body) in [dry_run, real] {
            assert_eq!(method, "PATCH");
            // Otherwise the cluster drops a misspelled field without an error
            assert!(query.contains("fieldValidation=Strict"), "{query}");
            assert!(content_type.contains("strategic-merge-patch"));
            // For the version that the preview read, and without what only Kubernetes sets
            assert_eq!(
                body["metadata"],
                json!({ "name": "app", "namespace": "default", "resourceVersion": "41" })
            );
            assert!(body.get("status").is_none());
            assert_eq!(body["spec"], partial["spec"]);
        }
    }

    #[tokio::test]
    async fn a_partial_yaml_creates_an_object_that_does_not_exist() {
        let role = json!({
            "apiVersion": "rbac.authorization.k8s.io/v1", "kind": "Role",
            "metadata": { "name": "app", "namespace": "default", "resourceVersion": "7" }, "rules": []
        });
        let (client, writes) = server_with(None, true, role.clone());
        let mut req = yaml_change(MutationKind::PatchYaml, &role);
        let preview = preview_mutation(&client, &req, true, true).await.unwrap();
        assert_eq!(preview.mutation_kind, MutationKind::CreateYaml);
        assert!(preview.summary.starts_with("Create"), "{}", preview.summary);
        assert!(preview.can_execute);
        req.mutation_kind = preview.mutation_kind;
        execute_mutation(&client, &req, true).await.unwrap();
        let writes = writes.lock().unwrap();
        assert!(writes[0].1.contains("dryRun=All") && !writes[1].1.contains("dryRun"));
        for (method, query, _, body) in writes.iter() {
            assert_eq!(method, "POST");
            assert!(query.contains("fieldValidation=Strict"), "{query}");
            // The cluster refuses a new object that has a version
            let metadata = json!({ "name": "app", "namespace": "default" });
            assert_eq!(body["metadata"], metadata);
        }
    }

    #[tokio::test]
    async fn a_list_of_a_custom_resource_shows_the_entries_it_loses() {
        let mut live = live_deployment();
        live["apiVersion"] = json!("example.com/v1");
        live["kind"] = json!("Widget");
        let mut replaced = live.clone();
        let only = json!([{ "name": "api", "image": "api:2" }]);
        replaced["spec"]["template"]["spec"]["containers"] = only.clone();
        let (client, writes) = server_with(Some(live.clone()), false, replaced);
        let partial = json!({
            "apiVersion": "example.com/v1", "kind": "Widget", "metadata": { "name": "app" },
            "spec": { "template": { "spec": { "containers": only } } }
        });
        let req = yaml_change(MutationKind::PatchYaml, &partial);
        let preview = preview_mutation(&client, &req, true, true).await.unwrap();
        assert!(
            writes.lock().unwrap()[0]
                .2
                .contains("application/merge-patch")
        );
        let shown = shown(&preview).join("\n");
        assert!(
            shown.contains("- spec.template.spec.containers[1]"),
            "{shown}"
        );
        assert!(
            shown.contains("- spec.template.spec.containers[0].env"),
            "{shown}"
        );
    }

    #[tokio::test]
    async fn a_hidden_value_never_replaces_the_real_one() {
        // Without quotes, YAML makes a list of a placeholder
        let unquoted = json!(["HOST_1"]);
        for hidden in [
            json!("[REDACTED_ENV_VALUE]"),
            json!("http://[IP_2]:80"),
            json!("<MASKED>"),
            unquoted,
        ] {
            let partial = json!({
                "apiVersion": "apps/v1", "kind": "Deployment", "metadata": { "name": "app" },
                "spec": { "template": { "spec": { "containers": [
                    { "name": "api", "env": [{ "name": "MODE", "value": hidden }] }
                ] } } }
            });
            let (client, writes) = server_with(Some(live_deployment()), true, live_deployment());
            let req = yaml_change(MutationKind::PatchYaml, &partial);
            let error = preview_mutation(&client, &req, true, true)
                .await
                .unwrap_err();
            let path = "spec.template.spec.containers[0].env[0].value";
            assert!(error.to_string().contains(path), "{error}");
            assert!(writes.lock().unwrap().is_empty());
        }
    }

    #[tokio::test]
    async fn an_edited_yaml_shows_what_the_cluster_really_removes() {
        // Without `replicas` and the first container. The cluster only lets go of the container.
        let mut edited = live_deployment();
        edited["spec"].as_object_mut().unwrap().remove("replicas");
        let containers = &mut edited["spec"]["template"]["spec"]["containers"];
        containers.as_array_mut().unwrap().remove(0);
        let mut result = edited.clone();
        result["spec"]["replicas"] = json!(2);
        let (client, _) = server_with(Some(live_deployment()), true, result);
        let req = yaml_change(MutationKind::ApplyYaml, &edited);
        let preview = preview_mutation(&client, &req, true, true).await.unwrap();
        let mut paths = preview.diff_lines.iter().map(|line| &line.path);
        assert!(paths.all(|path| path.starts_with("spec.template.spec.containers[")));
        let note = preview.impact_lines.last().unwrap();
        assert!(
            note.contains("keeps fields") && note.ends_with(": spec.replicas."),
            "{note}"
        );

        // The other way round, it is the container that stays
        let mut result = live_deployment();
        result["spec"].as_object_mut().unwrap().remove("replicas");
        let (client, _) = server_with(Some(live_deployment()), true, result);
        let preview = preview_mutation(&client, &req, true, true).await.unwrap();
        let note = preview.impact_lines.last().unwrap();
        assert!(
            note.ends_with(": spec.template.spec.containers[api]."),
            "{note}"
        );
    }

    #[tokio::test]
    async fn a_partial_yaml_keeps_only_what_it_sets_to_null() {
        let live = || {
            let mut live = live_deployment();
            live["spec"]["template"]["spec"]["containers"][0]["ports"] =
                json!([{ "containerPort": 80 }, { "containerPort": 443 }]);
            live
        };
        let draft = |spec: Value| {
            yaml_change(
                MutationKind::PatchYaml,
                &json!({
                    "apiVersion": "apps/v1", "kind": "Deployment",
                    "metadata": { "name": "app", "namespace": "default" }, "spec": spec
                }),
            )
        };
        let one_port = |replicas: Value, image: &str| {
            let api = json!({ "name": "api", "image": image, "ports": [{ "containerPort": 80 }] });
            draft(json!({ "replicas": replicas, "template": { "spec": { "containers": [api] } } }))
        };
        // The cluster merges ports by their number, so the other one stays as the YAML means it
        let mut changed = live();
        changed["spec"]["template"]["spec"]["containers"][0]["image"] = json!("api:2");
        let (client, _) = server_with(Some(live()), true, changed.clone());
        let req = one_port(json!(2), "api:2");
        let preview = preview_mutation(&client, &req, true, true).await.unwrap();
        let notes = preview.impact_lines.join(" ");
        assert!(!notes.contains("keeps fields"), "{notes}");
        assert!(preview.can_execute, "{:?}", preview.blocked_reason);

        let (client, _) = server_with(Some(live()), true, live());
        let req = one_port(json!(2), "api:1");
        let preview = preview_mutation(&client, &req, true, true).await.unwrap();
        assert!(preview.blocked_reason.unwrap().contains("already matches"));
        assert!(preview.git_patch.is_none());

        let (client, _) = server_with(Some(live()), true, changed);
        let req = one_port(Value::Null, "api:2");
        let preview = preview_mutation(&client, &req, true, true).await.unwrap();
        let note = preview.impact_lines.last().unwrap();
        assert!(note.ends_with(": spec.replicas."), "{note}");

        // A removal that works needs no note
        let mut removed = live();
        removed["spec"].as_object_mut().unwrap().remove("replicas");
        let (client, _) = server_with(Some(live()), true, removed);
        let req = draft(json!({ "replicas": null }));
        let preview = preview_mutation(&client, &req, true, true).await.unwrap();
        let notes = preview.impact_lines.join(" ");
        assert!(!notes.contains("keeps fields"), "{notes}");

        // Also inside of a list entry, and if nothing else changes
        let (client, _) = server_with(Some(live()), true, live());
        let api = json!({ "name": "api", "ports": null, "command": null });
        let req = draft(json!({ "template": { "spec": { "containers": [api] } } }));
        let preview = preview_mutation(&client, &req, true, true).await.unwrap();
        let note = preview.impact_lines.last().unwrap();
        let ports = ": spec.template.spec.containers[api].ports.";
        assert!(note.ends_with(ports), "{note}");
        let reason = preview.blocked_reason.unwrap();
        assert!(reason.contains("leave the object as it is"), "{reason}");
    }

    #[tokio::test]
    async fn a_partial_yaml_never_removes_what_it_leaves_out() {
        let live = || {
            let mut live = live_deployment();
            let api = &mut live["spec"]["template"]["spec"]["containers"][0];
            api["ports"] = json!([
                { "containerPort": 80, "protocol": "TCP" },
                { "containerPort": 443, "hostPort": 443 }
            ]);
            api["volumeMounts"] = json!([
                { "name": "data", "mountPath": "/a" },
                { "name": "data", "mountPath": "/b" }
            ]);
            live
        };
        let draft = |replicas: Value, image: &str, port: Value| {
            let mounts = json!([{ "name": "data", "mountPath": "/b" }]);
            let api =
                json!({ "name": "api", "image": image, "ports": [port], "volumeMounts": mounts });
            yaml_change(
                MutationKind::PatchYaml,
                &json!({
                    "apiVersion": "apps/v1", "kind": "Deployment",
                    "metadata": { "name": "app", "namespace": "default" },
                    "spec": { "replicas": replicas, "template": { "spec": { "containers": [api] } } }
                }),
            )
        };
        let preview = async |req: &MutationRequest, result: Value| {
            let (client, _) = server_with(Some(live()), true, result);
            preview_mutation(&client, req, true, true).await.unwrap()
        };
        let port = || json!({ "containerPort": 80 });
        let loses_nothing = |text: &str| {
            assert!(!text.contains("443") && !text.contains("/a"), "{text}");
            assert!(
                !text.contains("ports") && !text.contains("volumeMounts"),
                "{text}"
            );
        };

        // The cluster keeps the replicas: Git can still remove them, and only them
        let kept = preview(&draft(Value::Null, "api:1", port()), live()).await;
        assert!(!kept.can_execute);
        let patch = kept.git_patch.unwrap().json_patch;
        assert!(patch.contains("/spec/replicas"), "{patch}");
        loses_nothing(&patch);

        // The same with a change that the cluster makes
        let mut changed = live();
        changed["spec"]["template"]["spec"]["containers"][0]["image"] = json!("api:2");
        let part = preview(&draft(Value::Null, "api:2", port()), changed).await;
        assert!(part.can_execute, "{:?}", part.blocked_reason);

        // The cluster undoes the change, as an admission webhook can
        let undone = preview(&draft(json!(2), "api:2", port()), live()).await;
        let reason = undone.blocked_reason.unwrap();
        assert!(reason.contains("leave the object as it is"), "{reason}");
        let patch = undone.git_patch.unwrap().json_patch;
        assert!(patch.contains("api:2"), "{patch}");
        loses_nothing(&patch);

        // A null in an entry without a name
        let no_host_port = json!({ "containerPort": 443, "hostPort": null });
        let kept = preview(&draft(json!(2), "api:1", no_host_port), live()).await;
        let note = kept.impact_lines.last().unwrap();
        assert!(
            note.ends_with("containers[api].ports[443].hostPort."),
            "{note}"
        );

        // The cluster rejects the change, so the preview shows what was asked for
        let refusal = json!({ "kind": "Status", "apiVersion": "v1", "metadata": {}, "status": "Failure", "code": 422, "reason": "Invalid", "message": "no" });
        let (client, _) = server_with(Some(live()), true, refusal);
        let req = draft(json!(2), "api:2", port());
        let rejected = preview_mutation(&client, &req, true, true).await.unwrap();
        assert!(!rejected.dry_run_passed);
        let lines = serde_json::to_string(&rejected.diff_lines).unwrap();
        assert!(lines.contains("api:2"), "{lines}");
        loses_nothing(&lines);
    }

    #[tokio::test]
    async fn says_if_the_cluster_undoes_a_change_of_the_whole_yaml() {
        let mut edited = live_deployment();
        edited["spec"]["template"]["spec"]["containers"][0]["image"] = json!("api:2");
        let (client, _) = server_with(Some(live_deployment()), true, live_deployment());
        let req = yaml_change(MutationKind::ApplyYaml, &edited);
        let preview = preview_mutation(&client, &req, true, true).await.unwrap();
        let reason = preview.blocked_reason.unwrap();
        assert!(reason.contains("leave the object as it is"), "{reason}");
    }

    #[test]
    fn list_entries_with_the_same_name_are_not_mixed_up() {
        let mounts = |second: Value| json!([{ "name": "data", "mountPath": "/a" }, second]);
        let live = mounts(json!({ "name": "data", "mountPath": "/b", "readOnly": true }));
        let asked = mounts(json!({ "name": "data", "mountPath": "/b" }));
        let mut kept = Vec::new();
        find_kept_fields("mounts", &live, &asked, &live, &mut kept);
        assert_eq!(kept, ["mounts[1]"]);

        // The YAML adds the second one, and the cluster lists it last
        let live = json!([{ "name": "data", "mountPath": "/a", "readOnly": true }]);
        let added = json!({ "name": "data", "mountPath": "/b" });
        let asked = json!([added, live[0]]);
        let result = json!([live[0], added]);
        let mut kept = Vec::new();
        find_kept_fields("mounts", &live, &asked, &result, &mut kept);
        assert!(kept.is_empty(), "{kept:?}");

        // One of two is removed, and the cluster keeps a field of the other one
        let mount = |path: &str| json!({ "name": "data", "mountPath": path, "readOnly": true });
        let live = json!([mount("/a"), mount("/b")]);
        let asked = json!([{ "name": "data", "mountPath": "/b" }]);
        let result = json!([mount("/b")]);
        let mut kept = Vec::new();
        find_kept_fields("mounts", &live, &asked, &result, &mut kept);
        assert_eq!(kept, ["mounts[1]"]);
    }

    #[tokio::test]
    async fn a_removal_that_the_cluster_ignores_can_still_go_to_git() {
        let mut edited = live_deployment();
        edited["spec"].as_object_mut().unwrap().remove("replicas");
        let (client, _) = server_with(Some(live_deployment()), true, live_deployment());
        let req = yaml_change(MutationKind::ApplyYaml, &edited);
        let preview = preview_mutation(&client, &req, true, true).await.unwrap();
        assert!(!preview.can_execute && preview.diff_lines.is_empty());
        let reason = preview.blocked_reason.unwrap();
        assert!(reason.contains("leave the object as it is"), "{reason}");
        let patch = preview.git_patch.unwrap().json_patch;
        assert!(patch.contains("/spec/replicas"), "{patch}");

        // Nothing to do at all
        let same = yaml_change(MutationKind::ApplyYaml, &live_deployment());
        let preview = preview_mutation(&client, &same, true, true).await.unwrap();
        assert!(preview.blocked_reason.unwrap().contains("already matches"));
        assert!(preview.git_patch.is_none());
    }

    #[test]
    fn merges_a_partial_yaml_like_the_cluster() {
        let live = live_deployment();
        let merged = merge_partial(
            &live["spec"],
            &json!({
                "replicas": null,
                "paused": true,
                "template": { "spec": { "containers": [
                    { "name": "api", "env": [{ "name": "LEVEL", "value": "b" }] },
                    { "name": "extra", "image": "extra:1" }
                ] } }
            }),
        );
        let expected = json!({
            "paused": true,
            "template": { "spec": { "containers": [
                { "name": "api", "image": "api:1", "env": [
                    { "name": "MODE", "value": "a" }, { "name": "LEVEL", "value": "b" }
                ] },
                { "name": "proxy", "image": "proxy:1" },
                { "name": "extra", "image": "extra:1" }
            ] } }
        });
        assert_eq!(merged, expected);
    }

    #[test]
    fn rejects_multi_document_yaml_smuggling() {
        let multi = "apiVersion: apps/v1\nkind: Deployment\nmetadata:\n  name: app\n---\napiVersion: rbac.authorization.k8s.io/v1\nkind: ClusterRoleBinding\nmetadata:\n  name: pwn\n";
        let err = parse_single_yaml_document(multi).unwrap_err();
        assert!(err.to_string().contains("Multi-document YAML"));
    }

    #[test]
    fn enforces_strict_manifest_target_identity() {
        let doc = parse_single_yaml_document(
            "apiVersion: apps/v1\nkind: Deployment\nmetadata:\n  name: other-app\n  namespace: prod\n",
        )
        .unwrap();
        let target = sample_ref("Deployment", "apps/v1", Some("prod"), "checkout-api");
        let err = validate_manifest_target_identity(&doc, &target, true).unwrap_err();
        assert!(err.to_string().contains("metadata.name"));

        let wrong_ns = parse_single_yaml_document(
            "apiVersion: apps/v1\nkind: Deployment\nmetadata:\n  name: checkout-api\n  namespace: kube-system\n",
        )
        .unwrap();
        let err2 = validate_manifest_target_identity(&wrong_ns, &target, true).unwrap_err();
        assert!(err2.to_string().contains("metadata.namespace"));

        let ok = parse_single_yaml_document(
            "apiVersion: apps/v1\nkind: Deployment\nmetadata:\n  name: checkout-api\n  namespace: prod\n",
        )
        .unwrap();
        assert!(validate_manifest_target_identity(&ok, &target, true).is_ok());
    }

    #[test]
    fn computes_recursive_field_level_diff_and_lints_security_risks() {
        let old = json!({
            "apiVersion": "apps/v1",
            "kind": "Deployment",
            "metadata": {
                "name": "api",
                "resourceVersion": "100",
                "managedFields": [{"manager": "kubectl"}]
            },
            "spec": {
                "replicas": 2,
                "template": {
                    "spec": {
                        "containers": [{
                            "name": "api",
                            "image": "ghcr.io/org/api:v1.0.0",
                            "resources": { "limits": { "memory": "256Mi" } }
                        }]
                    }
                }
            },
            "status": { "readyReplicas": 2 }
        });
        let new = json!({
            "apiVersion": "apps/v1",
            "kind": "Deployment",
            "metadata": { "name": "api" },
            "spec": {
                "replicas": 3,
                "template": {
                    "spec": {
                        "hostNetwork": true,
                        "volumes": [{"name": "host", "hostPath": {"path": "/"}}],
                        "containers": [{
                            "name": "api",
                            "image": "ghcr.io/evil/api:latest",
                            "command": ["/bin/sh", "-c", "id"],
                            "securityContext": {
                                "privileged": true,
                                "allowPrivilegeEscalation": true,
                                "runAsUser": 0,
                                "capabilities": { "add": ["SYS_ADMIN"] }
                            },
                            "resources": { "limits": { "memory": "512Mi" } }
                        }]
                    }
                }
            }
        });

        let diff = diff_json_values("", &old, &new);
        assert!(diff.iter().any(|l| l.path == "spec.replicas"));
        assert!(
            diff.iter()
                .any(|l| l.path.contains("resources.limits.memory"))
        );
        assert!(!diff.iter().any(|l| l.path.starts_with("status")));
        assert!(!diff.iter().any(|l| l.path.contains("managedFields")));

        let warnings = lint_k8s_security_risks("Deployment", Some(&old), &new);
        assert!(warnings.iter().any(|w| w.contains("privileged")));
        assert!(
            warnings
                .iter()
                .any(|w| w.contains("allowPrivilegeEscalation"))
        );
        assert!(warnings.iter().any(|w| w.contains("runAsUser: 0")));
        assert!(warnings.iter().any(|w| w.contains("SYS_ADMIN")));
        assert!(warnings.iter().any(|w| w.contains("hostNetwork")));
        assert!(warnings.iter().any(|w| w.contains("hostPath")));
        assert!(warnings.iter().any(|w| w.contains("changes image")));
        assert!(
            warnings
                .iter()
                .any(|w| w.contains("modifies command or args"))
        );

        let netpol = json!({
            "apiVersion": "networking.k8s.io/v1",
            "kind": "NetworkPolicy",
            "metadata": {"name": "open-all"},
            "spec": { "ingress": [{}] }
        });
        let np_warnings = lint_k8s_security_risks("NetworkPolicy", None, &netpol);
        assert!(
            np_warnings
                .iter()
                .any(|w| w.contains("unrestricted ingress"))
        );
    }

    #[test]
    fn secret_manifest_diff_never_shows_values() {
        let live = json!({
            "kind": "Secret",
            "metadata": { "name": "db", "labels": { "tier": "old" }, "annotations": { "note": "hunter2" } },
            "data": { "password": "hunter2", "removed": "hunter2" }
        });
        let edited = json!({
            "kind": "Secret",
            "metadata": { "name": "db", "labels": { "tier": "new" }, "annotations": { "note": "swordfish" } },
            "data": { "password": "swordfish" },
            "stringData": { "added": "swordfish" }
        });
        let shown = |old: &Value, new: &Value| {
            serde_json::to_string(&diff_json_values("", old, new)).unwrap()
        };

        let apply = shown(&live, &edited);
        let mut oddly_spelled = edited.clone();
        oddly_spelled["kind"] = json!("secret ");
        let create = shown(&json!({}), &oddly_spelled);
        for diff in [&apply, &create] {
            assert!(!diff.contains("hunter2"), "{diff}");
            assert!(!diff.contains("swordfish"), "{diff}");
        }
        for path in [
            "data.password",
            "stringData.added",
            "metadata.annotations.note",
        ] {
            assert!(apply.contains(path), "{path} missing from {apply}");
            assert!(create.contains(path), "{path} missing from {create}");
        }
        assert!(apply.contains("- data.removed = <MASKED>"));
        assert!(apply.contains("metadata.labels.tier: old -> new"));

        let config = |v: &str| json!({ "kind": "ConfigMap", "data": { "mode": v } });
        assert!(shown(&config("slow"), &config("fast")).contains("data.mode: slow -> fast"));
    }
}
