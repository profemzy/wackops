use crate::{WackOpsEngine, is_current, unreadable_error};
use futures::future::join_all;
use std::time::Instant;
use wackops_domain::{
    AI_SERVICE_KINDS, ApiResourceDescriptor, ContextId, ErrorDetail, Generation, GpuDetails,
    GpuOverview, NamespaceScope, RequestState, ResourceRef, ResourceSummary, ScopedResponse,
    UnreadSource,
};
use wackops_graph::{
    DeviceGaps, PodsRead, add_devices, add_queues, add_scaling, build_gpu_overview, claims_gpus,
    describe_gpu_node, describe_gpu_pod, hides_gpus, offers_any_gpu, offers_gpus, uses_claims,
    waits_for_devices,
};
use wackops_kube::KubeError;
use wackops_kube::client::{get_resource_summary, list_pods_on_node, list_slices_on_node};

type Listed = ScopedResponse<Vec<ResourceSummary>>;

fn unread(resource: impl Into<String>, error: Option<ErrorDetail>) -> UnreadSource {
    UnreadSource {
        resource: resource.into(),
        error: error.unwrap_or_else(unreadable_error),
    }
}

/// Whether some Pods may hold GPUs or wait for them without a sign of it.
pub(crate) fn hides_claims(unread_devices: &[UnreadSource]) -> bool {
    unread_devices
        .iter()
        .any(|u| u.resource == "ResourceClaims")
}

fn kinds_unknown(what: &str) -> ErrorDetail {
    let message = format!("WackOps does not know yet if this cluster {what}. Sync the cluster.");
    ErrorDetail::new("KINDS_UNKNOWN", &message, None, true, None)
}

/// The objects of Dynamic Resource Allocation (DRA) that say which GPUs there are and who has them.
#[derive(Default)]
pub(crate) struct Devices {
    objects: Vec<ResourceSummary>,
    gaps: DeviceGaps,
    /// What could not be read and matters for the GPUs of the cluster.
    pub unread: Vec<UnreadSource>,
}

impl Devices {
    /// Adds the GPUs to these Nodes, and to the Pods or workloads that use them.
    pub fn add_to(&self, nodes: &mut [ResourceSummary], pods: &mut [ResourceSummary]) {
        add_devices(nodes, pods, &self.objects, self.gaps);
    }
}

fn is_ai_service(kind: &ApiResourceDescriptor) -> bool {
    let mut known = AI_SERVICE_KINDS.iter();
    known.any(|known| known.group == kind.group && known.kind == kind.kind)
}

fn is_scaler(kind: &ApiResourceDescriptor) -> bool {
    (kind.group.as_str(), kind.kind.as_str()) == ("keda.sh", "ScaledObject")
}

fn is_queueing(kind: &ApiResourceDescriptor) -> bool {
    kind.group == "kueue.x-k8s.io"
        && matches!(
            kind.kind.as_str(),
            "ClusterQueue" | "LocalQueue" | "Workload"
        )
}

fn is_scaled(kind: &ApiResourceDescriptor) -> bool {
    kind.group == "apps" && matches!(kind.kind.as_str(), "Deployment" | "StatefulSet")
}

/// Objects in scope that the cluster may not know, next to Nodes and Pods.
#[derive(Default)]
struct AiObjects {
    services: Vec<ResourceSummary>,
    unread_services: Vec<UnreadSource>,
    /// KEDA ScaledObjects, and the Deployments and StatefulSets that they can scale.
    scalers: Vec<ResourceSummary>,
    scaled: Vec<ResourceSummary>,
    /// Kueue ClusterQueues, LocalQueues and Workloads.
    queues: Vec<ResourceSummary>,
    unread: Vec<UnreadSource>,
}

impl WackOpsEngine {
    pub async fn get_gpu_overview(
        &self,
        context_id: &ContextId,
        generation: Generation,
        scope: &NamespaceScope,
    ) -> ScopedResponse<GpuOverview> {
        let start = Instant::now();
        let all = NamespaceScope::AllNamespaces;
        let (mut nodes, mut pods, found) = tokio::join!(
            self.list_resources(
                context_id,
                generation,
                "nodes",
                Some("v1"),
                &NamespaceScope::ClusterScoped,
            ),
            // A GPU can be held from any namespace
            self.list_resources(context_id, generation, "pods", Some("v1"), &all),
            self.read_ai_objects(context_id, generation, scope),
        );
        // Without access to all namespaces, the one in scope still shows its own workloads
        let mut scoped_pods = match scope {
            NamespaceScope::Single { .. } if pods.state == RequestState::Unauthorized => Some(
                self.list_resources(context_id, generation, "pods", Some("v1"), scope)
                    .await,
            ),
            _ => None,
        };

        let all_pods = match &mut scoped_pods {
            Some(scoped) => &mut scoped.data,
            None => &mut pods.data,
        };
        let slices = self.read_slices(context_id, None).await;
        let node_list = nodes.data.as_deref_mut().unwrap_or_default();
        let pod_list = all_pods.as_deref_mut().unwrap_or_default();
        let is_likely = !offers_any_gpu(node_list) || waits_for_devices(node_list, pod_list);
        let all = NamespaceScope::AllNamespaces;
        let devices = self
            .read_devices(context_id, slices, (node_list, pod_list), &all, is_likely)
            .await;
        devices.add_to(node_list, pod_list);

        let read = match (&pods.data, scoped_pods.as_ref().map(|p| &p.data)) {
            (Some(pods), _) => PodsRead::AllNamespaces(pods),
            (None, Some(Some(pods))) => PodsRead::Partial(pods),
            _ => PodsRead::Unread,
        };
        let mut overview =
            build_gpu_overview(nodes.data.as_deref(), read, &found.services, |pod| {
                scope.matches_namespace(pod.resource_ref.namespace.as_deref())
            });
        add_scaling(
            &mut overview,
            read,
            &found.services,
            &found.scalers,
            &found.scaled,
        );
        add_queues(&mut overview, &found.queues);
        if !is_current(nodes.state) {
            overview.unread.push(unread("Nodes", nodes.error.clone()));
        }
        if !is_current(pods.state) {
            let name = match read {
                PodsRead::Partial(_) => "Pods in other namespaces",
                _ => "Pods",
            };
            overview.unread.push(unread(name, pods.error.clone()));
            overview.pods_complete = false;
        }
        overview.services_complete = found.unread_services.is_empty();
        overview.unread.extend(found.unread_services);
        overview.unread.extend(found.unread);
        // A Pod that waits with a claim looks like one without GPUs
        overview.pods_complete &= !hides_claims(&devices.unread);
        overview.unread.extend(devices.unread);

        let duration_ms = start.elapsed().as_millis() as u64;
        let pods: &Listed = scoped_pods.as_ref().unwrap_or(&pods);
        if is_current(nodes.state) || is_current(pods.state) {
            return ScopedResponse::live(
                context_id.clone(),
                generation,
                scope.clone(),
                overview,
                duration_ms,
            );
        }
        let has_data = nodes.data.is_some() || pods.data.is_some();
        ScopedResponse::failure(
            context_id.clone(),
            generation,
            scope.clone(),
            pods.state,
            pods.error.clone().unwrap_or_else(unreadable_error),
            has_data.then_some(overview),
            pods.last_success_at,
            duration_ms,
        )
    }

    async fn read_ai_objects(
        &self,
        context_id: &ContextId,
        generation: Generation,
        scope: &NamespaceScope,
    ) -> AiObjects {
        let kinds = self.list_api_resources(context_id, generation).await;
        let Some(kinds) = kinds.data else {
            return AiObjects {
                unread_services: vec![unread("AI services", kinds.error)],
                ..Default::default()
            };
        };
        let list = async |is_wanted: fn(&ApiResourceDescriptor) -> bool| {
            let wanted = kinds.iter().filter(|d| is_wanted(d));
            self.list_installed(wanted, context_id, generation, scope)
                .await
        };
        let scaling = async {
            let (scalers, mut failed) = list(is_scaler).await;
            if scalers.is_empty() {
                return (scalers, Vec::new(), failed);
            }
            let (scaled, unread) = list(is_scaled).await;
            failed.extend(unread);
            (scalers, scaled, failed)
        };
        let ((services, unread_services), (scalers, scaled, mut unread), (queues, unread_queues)) =
            tokio::join!(list(is_ai_service), scaling, list(is_queueing));
        unread.extend(unread_queues);
        AiObjects {
            services,
            unread_services,
            scalers,
            scaled,
            queues,
            unread,
        }
    }

    /// Every ResourceSlice, or the ones of one node. Nothing if the cluster does not have Dynamic
    /// Resource Allocation (DRA).
    pub(crate) async fn read_slices(
        &self,
        context_id: &ContextId,
        node: Option<&str>,
    ) -> Result<Vec<ResourceSummary>, ErrorDetail> {
        let Some(slices) = self.device_kind(context_id, "resourceslices").await? else {
            return Ok(Vec::new());
        };
        let Some(node) = node else {
            return self
                .read_list(context_id, &slices, &NamespaceScope::AllNamespaces)
                .await;
        };
        let client = self.get_or_build_client(context_id).await;
        let client = client.map_err(|e| e.to_error_detail())?;
        let list = list_slices_on_node(&client, context_id, &slices, node);
        list.await.map_err(|e| e.to_error_detail())
    }

    async fn read_device_objects(
        &self,
        context_id: &ContextId,
        plural: &str,
        scope: &NamespaceScope,
    ) -> Result<Vec<ResourceSummary>, ErrorDetail> {
        match self.device_kind(context_id, plural).await? {
            Some(kind) => self.read_list(context_id, &kind, scope).await,
            None => Ok(Vec::new()),
        }
    }

    async fn device_kind(
        &self,
        context_id: &ContextId,
        plural: &str,
    ) -> Result<Option<ApiResourceDescriptor>, ErrorDetail> {
        if self.demo_clusters.read().await.contains_key(context_id) {
            return Ok(None);
        }
        let contexts = self.contexts.read().await;
        let context = contexts.get(context_id);
        let mut all = context.iter().flat_map(|c| &c.descriptors);
        let found = all.find(|d| {
            // Taint rules are newer than the rest, which Kubernetes 1.34 has in v1
            let is_readable =
                d.api_version == "resource.k8s.io/v1" || d.plural == "devicetaintrules";
            d.group == "resource.k8s.io" && d.plural == plural && is_readable
        });
        match context.is_some_and(|c| c.descriptors_discovered) {
            _ if found.is_some() => Ok(found.cloned()),
            true => Ok(None),
            false => Err(kinds_unknown("offers GPUs through DRA")),
        }
    }

    /// Whether a DRA driver offers GPUs on this Node, which the Node itself does not show.
    pub(crate) async fn has_devices(&self, node: &ResourceRef) -> bool {
        if node.kind != "Node" {
            return false;
        }
        let slices = self.read_slices(&node.context_id, Some(&node.name)).await;
        offers_gpus(&slices.unwrap_or_default())
    }

    /// Reads what belongs to the slices, if they or the Pods have to do with GPUs. Most clusters do
    /// not use DRA, and then a user without access to it misses nothing. `is_likely` says that
    /// something else points to GPUs from DRA. `claims_in` has the claims of these Pods.
    pub(crate) async fn read_devices(
        &self,
        context_id: &ContextId,
        slices: Result<Vec<ResourceSummary>, ErrorDetail>,
        (nodes, pods): (&[ResourceSummary], &[ResourceSummary]),
        claims_in: &NamespaceScope,
        is_likely: bool,
    ) -> Devices {
        let has_claims = uses_claims(pods);
        let hides_gpus = nodes.iter().any(|node| hides_gpus(node, pods));
        let is_likely = is_likely || hides_gpus;
        let (slices, slices_error) = match slices {
            Ok(slices) => (slices, None),
            Err(error) => (Vec::new(), Some(error)),
        };
        let has_gpus = offers_gpus(&slices);
        if !has_gpus && !has_claims && (slices_error.is_none() || !is_likely) {
            return Devices::default();
        }
        let mut devices = Devices {
            objects: slices,
            ..Default::default()
        };
        let mut failed = Vec::new();
        if has_gpus || has_claims {
            let all = &NamespaceScope::AllNamespaces;
            let (claims, classes, taints) = tokio::join!(
                self.read_device_objects(context_id, "resourceclaims", claims_in),
                self.read_device_objects(context_id, "deviceclasses", all),
                self.read_device_objects(context_id, "devicetaintrules", all),
            );
            devices.gaps.claims = claims.is_err();
            for (kind, list) in [
                ("ResourceClaims", claims),
                ("DeviceClasses", classes),
                ("DeviceTaintRules", taints),
            ] {
                match list {
                    Ok(list) => devices.objects.extend(list),
                    Err(error) => failed.push(unread(kind, Some(error))),
                }
            }
        }
        let claims_gpus = devices.gaps.claims || claims_gpus(pods, &devices.objects);
        match slices_error {
            // The claims are for devices of another kind
            None if !has_gpus => {}
            Some(_) if !claims_gpus && !is_likely => return Devices::default(),
            None => devices.unread = failed,
            Some(error) => {
                // A Pod that waits for another kind of GPU says nothing about the known ones
                devices.gaps.slices = claims_gpus || !offers_any_gpu(nodes);
                devices.gaps.some_slices = hides_gpus;
                devices.unread = vec![unread("ResourceSlices", Some(error))];
                devices.unread.extend(failed);
            }
        }
        devices
    }

    /// For Home and the incidents, which also list what could not be read.
    pub(crate) async fn add_gpus_from_dra(
        &self,
        context_id: &ContextId,
        slices: Result<Vec<ResourceSummary>, ErrorDetail>,
        nodes: &mut Listed,
        pods: &mut Listed,
    ) -> Vec<UnreadSource> {
        let nodes = nodes.data.as_deref_mut().unwrap_or_default();
        let pods = pods.data.as_deref_mut().unwrap_or_default();
        let is_likely = waits_for_devices(nodes, pods);
        let all = NamespaceScope::AllNamespaces;
        let devices = self
            .read_devices(context_id, slices, (nodes, pods), &all, is_likely)
            .await;
        devices.add_to(nodes, pods);
        devices.unread
    }

    /// GPUs of one Node, or the ones that a Pod uses.
    pub async fn get_gpu_details(
        &self,
        target: &ResourceRef,
        generation: Generation,
    ) -> ScopedResponse<GpuDetails> {
        let start = Instant::now();
        let context_id = target.context_id.clone();
        let scope = match &target.namespace {
            Some(namespace) => NamespaceScope::Single {
                namespace: namespace.clone(),
            },
            None => NamespaceScope::ClusterScoped,
        };
        let details = match target.kind.as_str() {
            "Node" => self.node_gpu_details(target).await,
            "Pod" => self.pod_gpu_details(target).await,
            _ => Ok(GpuDetails::default()),
        };
        let duration_ms = start.elapsed().as_millis() as u64;
        match details {
            Ok(details) => {
                ScopedResponse::live(context_id, generation, scope, details, duration_ms)
            }
            Err(e) => ScopedResponse::failure(
                context_id,
                generation,
                scope,
                e.to_request_state(),
                e.to_error_detail(),
                None,
                None,
                duration_ms,
            ),
        }
    }

    async fn node_gpu_details(&self, target: &ResourceRef) -> Result<GpuDetails, KubeError> {
        let (node, mut pods, slices) = tokio::join!(
            self.read_summary(target),
            self.read_pods_on(target),
            self.read_slices(&target.context_id, Some(&target.name)),
        );
        let mut node = node?;
        let pod_list = pods.as_deref_mut().unwrap_or_default();
        let node_list = std::slice::from_mut(&mut node);
        let is_likely = !offers_any_gpu(node_list);
        let all = NamespaceScope::AllNamespaces;
        let devices = self
            .read_devices(
                &target.context_id,
                slices,
                (node_list, pod_list),
                &all,
                is_likely,
            )
            .await;
        devices.add_to(node_list, pod_list);
        let mut failed = devices.unread;
        let read = match &pods {
            Ok(pods) => PodsRead::AllNamespaces(pods),
            Err(e) => {
                failed.push(unread("Pods on this node", Some(e.to_error_detail())));
                PodsRead::Unread
            }
        };
        let node = describe_gpu_node(&node, read);
        Ok(GpuDetails {
            // A node without GPUs misses nothing
            unread: if node.is_some() { failed } else { Vec::new() },
            node,
            pod: None,
        })
    }

    async fn pod_gpu_details(&self, target: &ResourceRef) -> Result<GpuDetails, KubeError> {
        let context_id = &target.context_id;
        let mut pod = self.read_summary(target).await?;
        let slices = match uses_claims(std::slice::from_ref(&pod)) {
            true => self.read_slices(context_id, pod.node_name.as_deref()).await,
            false => Ok(Vec::new()),
        };
        let pod_list = std::slice::from_mut(&mut pod);
        // Also for users who may only read this namespace
        let claims_in = match &target.namespace {
            Some(namespace) => NamespaceScope::Single {
                namespace: namespace.clone(),
            },
            None => NamespaceScope::AllNamespaces,
        };
        let devices = self
            .read_devices(context_id, slices, (&[], pod_list), &claims_in, false)
            .await;
        devices.add_to(&mut [], pod_list);
        let mut details = GpuDetails {
            pod: describe_gpu_pod(&pod),
            node: None,
            unread: devices.unread.clone(),
        };
        let holds_gpus = details.pod.as_ref().is_some_and(|p| p.pod.gpus > 0);
        let Some(name) = pod.node_name.clone().filter(|_| holds_gpus) else {
            return Ok(details);
        };
        let node = ResourceRef {
            context_id: target.context_id.clone(),
            api_version: "v1".into(),
            kind: "Node".into(),
            plural: "nodes".into(),
            namespace: None,
            name,
            uid: String::new(),
            resource_version: None,
        };
        match self.read_summary(&node).await {
            Ok(mut node) => {
                devices.add_to(std::slice::from_mut(&mut node), &mut []);
                details.node = describe_gpu_node(&node, PodsRead::Partial(&[pod]));
            }
            Err(e) => {
                let name = format!("Node {}", node.name);
                details.unread.push(unread(name, Some(e.to_error_detail())));
            }
        }
        Ok(details)
    }

    pub(crate) async fn read_summary(
        &self,
        target: &ResourceRef,
    ) -> Result<ResourceSummary, KubeError> {
        if let Some(demo) = self.demo_clusters.read().await.get(&target.context_id) {
            if demo.simulated_offline {
                return Err(KubeError::Offline("simulated".into()));
            }
            let mut all = demo.resources.iter().map(|r| (&r.resource_ref, r));
            let found = all.find(|(r, _)| {
                (&r.kind, &r.namespace, &r.name) == (&target.kind, &target.namespace, &target.name)
            });
            return found
                .map(|(_, summary)| summary.clone())
                .ok_or_else(|| KubeError::NotFound(target.name.clone()));
        }
        let client = self.get_or_build_client(&target.context_id).await?;
        get_resource_summary(&client, target).await
    }

    async fn read_pods_on(&self, node: &ResourceRef) -> Result<Vec<ResourceSummary>, KubeError> {
        if let Some(demo) = self.demo_clusters.read().await.get(&node.context_id) {
            let on_node = demo.resources.iter().filter(|r| {
                r.resource_ref.kind == "Pod" && r.node_name.as_ref() == Some(&node.name)
            });
            return Ok(on_node.cloned().collect());
        }
        let client = self.get_or_build_client(&node.context_id).await?;
        list_pods_on_node(&client, &node.context_id, &node.name).await
    }

    /// Reads the AI services of the kinds that the last sync found.
    pub(crate) async fn known_ai_services(
        &self,
        context_id: &ContextId,
        scope: &NamespaceScope,
    ) -> (Vec<ResourceSummary>, Vec<UnreadSource>) {
        let kinds = {
            let contexts = self.contexts.read().await;
            let known = contexts
                .get(context_id)
                .filter(|c| c.descriptors_discovered);
            known.map(|c| c.descriptors.clone())
        };
        let Some(kinds) = kinds else {
            let error = kinds_unknown("has AI services");
            return (Vec::new(), vec![unread("AI services", Some(error))]);
        };
        let lists = join_all(kinds.iter().filter(|d| is_ai_service(d)).map(async |d| {
            let list = self.read_list(context_id, d, scope).await;
            (d.kind.clone(), list)
        }));
        let mut services = Vec::new();
        let mut failed = Vec::new();
        for (kind, list) in lists.await {
            match list {
                Ok(list) => services.extend(list),
                Err(error) => failed.push(unread(kind, Some(error))),
            }
        }
        (services, failed)
    }

    /// Reads only kinds that the cluster has, so clusters without them get no failing request.
    async fn list_installed(
        &self,
        kinds: impl Iterator<Item = &ApiResourceDescriptor>,
        context_id: &ContextId,
        generation: Generation,
        scope: &NamespaceScope,
    ) -> (Vec<ResourceSummary>, Vec<UnreadSource>) {
        let lists = join_all(kinds.map(async |d| {
            let list = self
                .list_resources(
                    context_id,
                    generation,
                    &d.plural,
                    Some(&d.api_version),
                    scope,
                )
                .await;
            (d.kind.clone(), list)
        }))
        .await;

        let mut objects = Vec::new();
        let mut failed = Vec::new();
        for (kind, list) in lists {
            if !is_current(list.state) {
                failed.push(unread(kind, list.error));
            }
            objects.extend(list.data.unwrap_or_default());
        }
        (objects, failed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::prod_kubeconfig;
    use serde_json::{Value, json};
    use std::collections::{BTreeSet, HashMap};
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use wackops_domain::{
        AiServiceCount, FindingCategory, FindingSeverity, GpuLive, GpuNode, GpuSharing, GpuSummary,
        GpuTotals, GpuUnit, GpuWorkload, HealthStatus, IncidentFinding, MutationKind,
        MutationRequest, ScalerState, SimulatedChange, StartStep, StartStepKind, StartStepState,
        WaitingGpuPods,
    };

    /// An API server with these objects. Any other path is not found, except that `denied` ones
    /// are forbidden.
    #[derive(Default)]
    struct Cluster {
        nodes: Vec<Value>,
        pods: Vec<Value>,
        services: Option<Vec<Value>>,
        ray_clusters: Option<Vec<Value>>,
        nim_services: Option<Vec<Value>>,
        /// In the namespace `ai`.
        deployments: Option<Vec<Value>>,
        replica_sets: Option<Vec<Value>>,
        stateful_sets: Option<Vec<Value>>,
        daemon_sets: Option<Vec<Value>>,
        scalers: Option<Vec<Value>>,
        queues: Option<Vec<Value>>,
        local_queues: Option<Vec<Value>>,
        queued: Option<Vec<Value>>,
        slices: Option<Vec<Value>>,
        claims: Option<Vec<Value>>,
        classes: Option<Vec<Value>>,
        taints: Option<Vec<Value>>,
        denied: Vec<&'static str>,
        /// What the exporter in each of these Pods answers. It never answers if this is empty.
        metrics: HashMap<&'static str, String>,
    }

    struct Connected {
        engine: WackOpsEngine,
        context: ContextId,
        generation: Generation,
        failed_requests: Arc<Mutex<Vec<String>>>,
        requests: Arc<Mutex<Vec<String>>>,
    }

    impl Cluster {
        async fn connect(self) -> Connected {
            let list = |items: &[Value]| json!({ "kind": "List", "metadata": {}, "items": items });
            let resource = |group: &str, version: &str, plural: &str, kind: &str, scope: &str| {
                json!({
                    "resource": plural, "scope": scope, "verbs": ["get", "list"],
                    "responseKind": { "group": group, "version": version, "kind": kind }
                })
            };
            let groups = |items: Vec<Value>| json!({ "kind": "APIGroupDiscoveryList", "apiVersion": "apidiscovery.k8s.io/v2", "metadata": {}, "items": items });
            let custom = [
                (
                    "serving.kserve.io",
                    "v1beta1",
                    "inferenceservices",
                    "InferenceService",
                    &self.services,
                ),
                (
                    "ray.io",
                    "v1",
                    "rayclusters",
                    "RayCluster",
                    &self.ray_clusters,
                ),
                (
                    "apps.nvidia.com",
                    "v1alpha1",
                    "nimservices",
                    "NIMService",
                    &self.nim_services,
                ),
                (
                    "keda.sh",
                    "v1alpha1",
                    "scaledobjects",
                    "ScaledObject",
                    &self.scalers,
                ),
                (
                    "kueue.x-k8s.io",
                    "v1beta2",
                    "clusterqueues",
                    "ClusterQueue",
                    &self.queues,
                ),
                (
                    "kueue.x-k8s.io",
                    "v1beta2",
                    "localqueues",
                    "LocalQueue",
                    &self.local_queues,
                ),
                (
                    "kueue.x-k8s.io",
                    "v1beta2",
                    "workloads",
                    "Workload",
                    &self.queued,
                ),
                (
                    "resource.k8s.io",
                    "v1",
                    "resourceslices",
                    "ResourceSlice",
                    &self.slices,
                ),
                (
                    "resource.k8s.io",
                    "v1",
                    "resourceclaims",
                    "ResourceClaim",
                    &self.claims,
                ),
                (
                    "resource.k8s.io",
                    "v1",
                    "deviceclasses",
                    "DeviceClass",
                    &self.classes,
                ),
                (
                    "resource.k8s.io",
                    // Kubernetes 1.36 does not have these in v1 yet
                    "v1beta2",
                    "devicetaintrules",
                    "DeviceTaintRule",
                    &self.taints,
                ),
                ("apps", "v1", "deployments", "Deployment", &self.deployments),
                (
                    "apps",
                    "v1",
                    "replicasets",
                    "ReplicaSet",
                    &self.replica_sets,
                ),
                (
                    "apps",
                    "v1",
                    "statefulsets",
                    "StatefulSet",
                    &self.stateful_sets,
                ),
                ("apps", "v1", "daemonsets", "DaemonSet", &self.daemon_sets),
            ];
            let mut api_groups: Vec<Value> = Vec::new();
            for (group, version, plural, kind, items) in &custom {
                let scope = match *kind {
                    "ClusterQueue" | "ResourceSlice" | "DeviceClass" | "DeviceTaintRule" => {
                        "Cluster"
                    }
                    _ => "Namespaced",
                };
                let api = resource(group, version, plural, kind, scope);
                let known = api_groups
                    .iter_mut()
                    .find(|g| g["metadata"]["name"] == *group);
                match known {
                    _ if items.is_none() => {}
                    Some(known) => {
                        let versions = known["versions"].as_array_mut().unwrap();
                        match versions.iter_mut().find(|v| v["version"] == *version) {
                            Some(v) => v["resources"].as_array_mut().unwrap().push(api),
                            None => versions.push(json!({ "version": version, "resources": [api] })),
                        }
                    }
                    None => api_groups.push(json!({
                        "metadata": { "name": group }, "versions": [{ "version": version, "resources": [api] }]
                    })),
                }
            }
            let in_payments: Vec<Value> = self
                .pods
                .iter()
                .filter(|p| p["metadata"]["namespace"] == "payments")
                .cloned()
                .collect();
            let mut answers = HashMap::from([
                ("/version".to_string(), json!({ "gitVersion": "v1.37.4", "major": "1", "minor": "37", "gitCommit": "", "gitTreeState": "", "buildDate": "", "goVersion": "", "compiler": "", "platform": "" })),
                ("/api".into(), groups(vec![json!({ "metadata": {}, "versions": [{ "version": "v1", "resources": [
                    resource("", "v1", "nodes", "Node", "Cluster"),
                    resource("", "v1", "pods", "Pod", "Namespaced"),
                ]}]})])),
                ("/apis".into(), groups(api_groups)),
                ("/api/v1/nodes".into(), list(&self.nodes)),
                ("/api/v1/pods".into(), list(&self.pods)),
                ("/api/v1/namespaces/payments/pods".into(), list(&in_payments)),
                ("/apis/apiextensions.k8s.io/v1/customresourcedefinitions".into(), list(&[])),
                ("/api/v1/namespaces".into(), list(&[])),
            ]);
            for (group, version, plural, _, items) in &custom {
                if let Some(items) = items {
                    answers.insert(format!("/apis/{group}/{version}/{plural}"), list(items));
                }
                if let Some(items) = items
                    .as_ref()
                    .filter(|_| matches!(*group, "apps" | "keda.sh"))
                {
                    let path = format!("/apis/{group}/{version}/namespaces/ai/{plural}");
                    for item in items {
                        let name = item["metadata"]["name"].as_str().unwrap();
                        answers.insert(format!("{path}/{name}"), item.clone());
                    }
                    answers.insert(path, list(items));
                    let pods = self.pods.iter();
                    let in_ai = pods.filter(|p| p["metadata"]["namespace"] == "ai").cloned();
                    let in_ai: Vec<Value> = in_ai.collect();
                    answers.insert("/api/v1/namespaces/ai/pods".into(), list(&in_ai));
                }
            }
            for node in &self.nodes {
                let name = node["metadata"]["name"].as_str().unwrap();
                answers.insert(format!("/api/v1/nodes/{name}"), node.clone());
                let pods = self.pods.iter();
                let on_node: Vec<Value> = pods
                    .filter(|p| p["spec"]["nodeName"] == name)
                    .cloned()
                    .collect();
                answers.insert(format!("/api/v1/pods on {name}"), list(&on_node));
                let slices = self.slices.iter().flatten();
                let slices = slices.filter(|s| s["spec"]["nodeName"] == *name);
                let claims = self.claims.iter().flatten().cloned().collect::<Vec<_>>();
                let in_ai = "/apis/resource.k8s.io/v1/namespaces/ai/resourceclaims";
                answers.insert(in_ai.into(), list(&claims));
                let path = "/apis/resource.k8s.io/v1/resourceslices";
                answers.insert(
                    format!("{path} on {name}"),
                    list(&slices.cloned().collect::<Vec<_>>()),
                );
            }
            for pod in &self.pods {
                let text = |field| pod["metadata"][field].as_str().unwrap();
                let (namespace, name) = (text("namespace"), text("name"));
                answers.insert(
                    format!("/api/v1/namespaces/{namespace}/pods/{name}"),
                    pod.clone(),
                );
            }
            for (pod, text) in self.metrics {
                answers.insert(
                    format!("/api/v1/namespaces/gpu-operator/pods/{pod}:9400/proxy/metrics"),
                    Value::String(text),
                );
            }
            let access = json!({ "kind": "SelfSubjectAccessReview", "apiVersion": "authorization.k8s.io/v1", "metadata": {}, "spec": {}, "status": { "allowed": !self.denied.contains(&"pods/proxy") } });
            answers.insert(
                "/apis/authorization.k8s.io/v1/selfsubjectaccessreviews".into(),
                access,
            );
            // Kubernetes selects by label, here by the two that exporters have
            for (query, key) in [
                ("app%3Dnvidia-dcgm-exporter", "app"),
                ("dcgm-exporter%2C", "app.kubernetes.io/name"),
            ] {
                let pods = self.pods.iter();
                let mut found: Vec<Value> = pods
                    .filter(|p| {
                        let label = p["metadata"]["labels"][key].as_str();
                        label.is_some_and(|name| name.ends_with("dcgm-exporter"))
                    })
                    .cloned()
                    .collect();
                answers.insert(query.into(), list(&found));
                for node in &self.nodes {
                    let name = node["metadata"]["name"].as_str().unwrap();
                    let (on_node, others) = found
                        .into_iter()
                        .partition(|p: &Value| p["spec"]["nodeName"] == name);
                    let on_node: Vec<Value> = on_node;
                    answers.insert(format!("{query} on {name}"), list(&on_node));
                    found = others;
                }
            }
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            let failed_requests = Arc::new(Mutex::new(Vec::new()));
            let requests = Arc::new(Mutex::new(Vec::new()));
            let (failed, denied) = (Arc::clone(&failed_requests), self.denied);
            let all_requests = Arc::clone(&requests);
            tokio::spawn(async move {
                let mut unanswered = Vec::new();
                while let Ok((mut socket, _)) = listener.accept().await {
                    let mut raw = Vec::new();
                    while !raw.windows(4).any(|end| end == b"\r\n\r\n") {
                        if socket.read_buf(&mut raw).await.unwrap_or(0) == 0 {
                            break;
                        }
                    }
                    let request = String::from_utf8_lossy(&raw).to_string();
                    // The body can come along with the headers
                    let (head, body) = request.split_once("\r\n\r\n").unwrap_or_default();
                    let length = head.to_ascii_lowercase().lines().find_map(|line| {
                        line.strip_prefix("content-length: ")?.parse::<usize>().ok()
                    });
                    let mut rest = vec![0; length.unwrap_or(0).saturating_sub(body.len())];
                    let _ = socket.read_exact(&mut rest).await;
                    // A dry run of a whole manifest answers with what it got
                    let sent = [body.as_bytes(), rest.as_slice()].concat();
                    let sent = serde_json::from_slice::<Value>(&sent).ok().filter(|sent| {
                        head.starts_with("PATCH ")
                            && sent.pointer("/spec/template/spec/containers").is_some()
                    });
                    let mut path = request.split([' ', '?']).nth(1).unwrap_or("").to_string();
                    let target = request.split(' ').nth(1).unwrap_or("");
                    for query in ["app%3Dnvidia-dcgm-exporter", "dcgm-exporter%2C"] {
                        if path == "/api/v1/pods" && target.contains(query) {
                            path = query.to_string();
                        }
                    }
                    if let Some((_, query)) = target.split_once("fieldSelector=spec.nodeName%3D") {
                        let node = query.split('&').next().unwrap_or_default();
                        path = format!("{path} on {node}");
                    }
                    all_requests.lock().unwrap().push(path.clone());
                    let refusal = |code: u16, reason: &str| json!({ "kind": "Status", "apiVersion": "v1", "metadata": {}, "status": "Failure", "code": code, "reason": reason, "message": reason });
                    // Rights are for the whole list, also if a request selects a part of it
                    let list_path = path.split(" on ").next().unwrap_or_default();
                    let is_denied = [path.as_str(), list_path]
                        .iter()
                        .any(|p| denied.contains(p));
                    let (status, body) = if is_denied {
                        ("403 Forbidden", refusal(403, "Forbidden"))
                    } else if let Some(answer) = sent.or_else(|| answers.get(&path).cloned()) {
                        ("200 OK", answer)
                    } else {
                        ("404 Not Found", refusal(404, "NotFound"))
                    };
                    if status != "200 OK" {
                        failed.lock().unwrap().push(path);
                    }
                    let body = match body {
                        Value::String(text) => text,
                        other => other.to_string(),
                    };
                    if body.is_empty() {
                        unanswered.push(socket);
                        continue;
                    }
                    let response = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = socket.write_all(response.as_bytes()).await;
                }
            });

            let engine = WackOpsEngine::new_for_test();
            let context = ContextId::new("prod");
            engine.apply_kubeconfigs(prod_kubeconfig(&url)).await;
            let (generation, _, _) = engine.select_context(context.clone()).await;
            engine.sync_context(&context).await;
            Connected {
                engine,
                context,
                generation,
                failed_requests,
                requests,
            }
        }

        async fn overview(self) -> GpuOverview {
            self.connect()
                .await
                .overview(&NamespaceScope::AllNamespaces)
                .await
        }
    }

    impl Connected {
        async fn overview(&self, scope: &NamespaceScope) -> GpuOverview {
            let res = self
                .engine
                .get_gpu_overview(&self.context, self.generation, scope)
                .await;
            assert_eq!(res.state, RequestState::Live, "{:?}", res.error);
            res.data.unwrap()
        }
    }

    fn node(name: &str, gpus: Value, labels: Value) -> Value {
        json!({
            "metadata": { "name": name, "uid": format!("node-{name}"), "labels": labels },
            "status": {
                "capacity": gpus, "allocatable": gpus,
                "conditions": [{ "type": "Ready", "status": "True" }]
            }
        })
    }

    /// A running Pod that is ready. Tests change what they are about.
    fn pod(namespace: &str, name: &str, node: &str, gpus: Value) -> Value {
        json!({
            "metadata": { "name": name, "namespace": namespace, "uid": format!("pod-{name}"), "labels": {} },
            "spec": { "nodeName": node, "containers": [{
                "name": "main", "image": "example/app:1", "resources": { "requests": gpus, "limits": gpus }
            }]},
            "status": {
                "phase": "Running",
                "conditions": [{ "type": "Ready", "status": "True", "lastTransitionTime": "2026-12-26T15:03:28Z" }],
                "containerStatuses": [{
                    "name": "main", "ready": true, "restartCount": 0,
                    "state": { "running": { "startedAt": "2026-12-26T15:03:08Z" } }
                }]
            }
        })
    }

    fn daemon_pod(name: &str, daemon_set: &str, node: &str) -> Value {
        let mut pod = pod("gpu-operator", name, node, json!({}));
        pod["metadata"]["ownerReferences"] = json!([
            { "apiVersion": "apps/v1", "kind": "DaemonSet", "name": daemon_set, "uid": "ds" }
        ]);
        pod
    }

    fn service(name: &str, status: Value) -> Value {
        json!({
            "metadata": { "name": name, "namespace": "ai", "uid": format!("svc-{name}") },
            "status": status
        })
    }

    /// The predictor Pod of a KServe service that first copies two model files.
    fn predictor(service: &str, node: &str) -> Value {
        let mut pod = pod(
            "ai",
            &format!("{service}-predictor-0"),
            node,
            json!({ "nvidia.com/gpu": "1" }),
        );
        pod["metadata"]["labels"] = json!({ "serving.kserve.io/inferenceservice": service });
        pod["spec"]["runtimeClassName"] = json!("nvidia-cdi");
        pod["spec"]["containers"][0]["image"] = json!("ghcr.io/ggml-org/llama.cpp:server-cuda");
        pod["spec"]["initContainers"] = json!([{ "name": "stage-model-artifact" }, { "name": "stage-mmproj-artifact" }, { "name": "set-sysctl" }]);
        pod["status"]["initContainerStatuses"] = json!([
            { "name": "stage-model-artifact", "restartCount": 0, "ready": true, "state": { "terminated": {
                "exitCode": 0, "reason": "Completed",
                "startedAt": "2026-12-26T15:01:18Z", "finishedAt": "2026-12-26T15:02:25Z" } } },
            { "name": "stage-mmproj-artifact", "restartCount": 0, "ready": true, "state": { "terminated": {
                "exitCode": 0, "reason": "Completed",
                "startedAt": "2026-12-26T15:03:04Z", "finishedAt": "2026-12-26T15:03:07Z" } } },
            { "name": "set-sysctl", "restartCount": 0, "ready": true, "state": { "terminated": { "exitCode": 0 } } }
        ]);
        pod
    }

    fn workload<'a>(overview: &'a GpuOverview, name: &str) -> &'a GpuWorkload {
        overview
            .workloads
            .iter()
            .find(|w| w.target.name == name)
            .unwrap_or_else(|| panic!("{name} is not listed"))
    }

    fn gpu_node<'a>(overview: &'a GpuOverview, name: &str) -> &'a GpuNode {
        overview
            .nodes
            .iter()
            .find(|n| n.target.name == name)
            .unwrap_or_else(|| panic!("{name} is not listed"))
    }

    fn rtx_labels() -> Value {
        json!({
            "nvidia.com/gpu.present": "true", "nvidia.com/gpu.product": "NVIDIA-GeForce-RTX-4090",
            "nvidia.com/gpu.family": "ada-lovelace", "nvidia.com/gpu.memory": "24564",
            "nvidia.com/gpu.count": "1", "nvidia.com/gpu.replicas": "1",
            "nvidia.com/gpu.sharing-strategy": "none", "nvidia.com/mig.strategy": "single",
            "nvidia.com/cuda.driver-version.full": "615.71.09",
            "nvidia.com/cuda.runtime-version.full": "13.4"
        })
    }

    #[tokio::test]
    async fn names_the_gitops_owner_of_each_workload() {
        let managed = |mut object: Value, id: &str| {
            object["metadata"]["annotations"] = json!({ "argocd.argoproj.io/tracking-id": id });
            object
        };
        let chat = managed(
            service("chat", json!({})),
            "models:serving.kserve.io/InferenceService:ai/chat",
        );
        let notebook = managed(
            pod("ai", "notebook-0", "gpu-1", gpus("1")),
            "lab:apps/StatefulSet:ai/notebook",
        );
        let connected = Cluster {
            services: Some(vec![chat, service("by-hand", json!({}))]),
            ..gpu_cluster(vec![notebook])
        }
        .connect()
        .await;
        let overview = connected.overview(&NamespaceScope::AllNamespaces).await;
        let owner = |name| {
            let owner = workload(&overview, name).gitops_owner.clone()?;
            Some((owner.tool, owner.app?, owner.created_from))
        };
        let argo = |app: &str, from: Option<&str>| {
            Some((
                "Argo CD".to_string(),
                app.to_string(),
                from.map(String::from),
            ))
        };
        assert_eq!(owner("chat"), argo("models", None));
        let source = Some("StatefulSet ai/notebook");
        assert_eq!(owner("notebook-0"), argo("lab", source));
        assert_eq!(owner("by-hand"), None);
    }

    #[tokio::test]
    async fn shows_what_keda_scales() {
        let deployment = |name: &str, replicas: i64, container: Value| {
            json!({
                "metadata": { "name": name, "namespace": "ai", "uid": format!("deploy-{name}") },
                "spec": { "replicas": replicas, "template": { "spec": { "containers": [container] } } }
            })
        };
        let scaler = |name: &str, target: &str, active: &str| {
            json!({
                "metadata": { "name": name, "namespace": "ai", "uid": format!("scaler-{name}") },
                "spec": {
                    "scaleTargetRef": { "name": target }, "maxReplicaCount": 4,
                    "triggers": [{ "type": "prometheus" }]
                },
                "status": { "conditions": [
                    { "type": "Ready", "status": "True" }, { "type": "Active", "status": active }
                ] }
            })
        };
        let gpu = json!({ "name": "main", "image": "example/app:1", "resources": { "limits": gpus("2") } });
        let server = json!({ "name": "main", "image": "ghcr.io/ggml-org/llama.cpp:server" });
        let web = json!({ "name": "main", "image": "example/web:1" });
        let mut served = deployment("chat-predictor", 0, gpu.clone());
        served["metadata"]["labels"] = json!({ "serving.kserve.io/inferenceservice": "chat" });
        let mut managed = deployment("whisper", 0, gpu.clone());
        managed["metadata"]["annotations"] =
            json!({ "argocd.argoproj.io/tracking-id": "models:apps/Deployment:ai/whisper" });
        let mut of_set = pod("ai", "rank-0", "gpu-1", gpus("1"));
        of_set["metadata"]["ownerReferences"] = json!([{
            "apiVersion": "apps/v1", "kind": "StatefulSet", "controller": true, "name": "rank", "uid": "set-rank"
        }]);
        let mut ending =
            of_deployment(pod("ai", "ending-v5-x", "gpu-1", gpus("1")), "ending", "v5");
        ending["metadata"]["deletionTimestamp"] = json!("2026-12-31T10:00:00Z");
        let mut closing = pod("ai", "closing-0", "gpu-1", gpus("1"));
        closing["metadata"]["ownerReferences"] = json!([{
            "apiVersion": "apps/v1", "kind": "StatefulSet", "controller": true, "name": "closing", "uid": "set-closing"
        }]);
        let of_kind = |kind: &str, mut scaler: Value| {
            scaler["spec"]["scaleTargetRef"]["kind"] = json!(kind);
            scaler
        };
        let cluster = |denied| Cluster {
            services: Some(vec![
                service("busy", json!({})),
                service("chat", json!({})),
                service("direct", json!({})),
                service("other", json!({})),
            ]),
            deployments: Some(vec![
                served.clone(),
                managed.clone(),
                deployment("llama", 0, server.clone()),
                deployment("web", 0, web.clone()),
                deployment("unscaled", 0, gpu.clone()),
                deployment("embed", 1, gpu.clone()),
                deployment("ending", 0, gpu.clone()),
                // Wanted, but without a Pod yet
                deployment("starting", 1, gpu.clone()),
            ]),
            stateful_sets: Some(vec![
                deployment("ranker", 0, gpu.clone()),
                deployment("closing", 0, gpu.clone()),
            ]),
            scalers: Some(vec![
                scaler("for-chat", "chat-predictor", "False"),
                scaler("for-whisper", "whisper", "False"),
                scaler("for-llama", "llama", "False"),
                scaler("for-web", "web", "False"),
                scaler("for-embed", "embed", "True"),
                scaler("for-busy", "busy-predictor", "True"),
                of_kind("StatefulSet", scaler("for-set", "rank", "True")),
                of_kind("StatefulSet", scaler("for-ranker", "ranker", "False")),
                scaler("for-ending", "ending", "False"),
                of_kind("StatefulSet", scaler("for-closing", "closing", "False")),
                scaler("for-starting", "starting", "True"),
                of_kind("InferenceService", scaler("for-direct", "direct", "True")),
            ]),
            denied,
            ..gpu_cluster(vec![
                of_deployment(pod("ai", "embed-v1-x", "gpu-1", gpus("1")), "embed", "v1"),
                of_deployment(
                    pod("payments", "embed-v2-x", "gpu-1", gpus("1")),
                    "embed",
                    "v2",
                ),
                of_deployment(pod("ai", "rank-v3-x", "gpu-1", gpus("1")), "rank", "v3"),
                of_deployment(predictor("busy", "gpu-1"), "busy-predictor", "v4"),
                of_set.clone(),
                ending.clone(),
                closing.clone(),
            ])
        };
        let connected = cluster(vec![]).connect().await;
        let overview = connected.overview(&NamespaceScope::AllNamespaces).await;
        let mut shown: Vec<_> = overview.workloads.iter().collect();
        shown.sort_by_key(|w| &w.target.name);
        let shown: Vec<_> = shown
            .iter()
            .map(|w| {
                let scaler = w.scaler.as_ref();
                let scaler = scaler.map(|s| (s.target.name.as_str(), s.facts.state));
                (w.target.name.as_str(), scaler)
            })
            .collect();
        let idle = |name| Some((name, ScalerState::Idle));
        let active = |name| Some((name, ScalerState::Active));
        assert_eq!(
            shown,
            [
                ("busy", active("for-busy")),
                ("chat", idle("for-chat")),
                ("closing-0", idle("for-closing")),
                ("direct", active("for-direct")),
                ("embed-v1-x", active("for-embed")),
                ("embed-v2-x", None),
                ("ending-v5-x", idle("for-ending")),
                ("llama", idle("for-llama")),
                ("other", None),
                ("rank-0", active("for-set")),
                ("rank-v3-x", None),
                ("ranker", idle("for-ranker")),
                ("whisper", idle("for-whisper")),
            ]
        );
        let whisper = workload(&overview, "whisper");
        assert_eq!(whisper.status_label, "Scaled to 0");
        assert_eq!(whisper.pods.as_ref().unwrap().total, 0);
        let owner = whisper.gitops_owner.as_ref().unwrap();
        assert_eq!(owner.app.as_deref(), Some("models"));
        let facts = &whisper.scaler.as_ref().unwrap().facts;
        assert_eq!((facts.min, facts.max), (0, 4));
        assert!(overview.unread.is_empty() && overview.services_complete);

        let mut embed = whisper.target.clone();
        (embed.name, embed.uid) = ("embed".into(), "deploy-embed".into());
        let change = SimulatedChange::ScaleToZero;
        let radius = connected
            .engine
            .simulate_change(&embed, change)
            .await
            .unwrap()
            .unwrap();
        let affected = radius.affected.iter();
        let affected: Vec<_> = affected.map(|a| a.resource.name.as_str()).collect();
        assert!(affected.contains(&"for-embed"), "{affected:?}");
        assert!(!affected.contains(&"for-whisper"), "{affected:?}");

        // Without KEDA, no Deployments are read
        let deployments = "/apis/apps/v1/deployments".to_string();
        assert!(connected.requests.lock().unwrap().contains(&deployments));
        let mut without = cluster(vec![]);
        without.scalers = None;
        let connected = without.connect().await;
        let overview = connected.overview(&NamespaceScope::AllNamespaces).await;
        assert!(overview.workloads.iter().all(|w| w.scaler.is_none()));
        assert!(!connected.requests.lock().unwrap().contains(&deployments));

        for (path, kind) in [
            ("/apis/keda.sh/v1alpha1/scaledobjects", "ScaledObject"),
            ("/apis/apps/v1/deployments", "Deployment"),
            ("/apis/apps/v1/statefulsets", "StatefulSet"),
        ] {
            let connected = cluster(vec![path]).connect().await;
            let overview = connected.overview(&NamespaceScope::AllNamespaces).await;
            let unread: Vec<_> = overview.unread.iter().map(|u| &u.resource).collect();
            assert_eq!(unread, [kind]);
            assert!(overview.services_complete, "{kind}");
        }
    }

    #[tokio::test]
    async fn shows_the_queues_of_kueue_and_what_waits_in_them() {
        let queue = |name: &str, resource: &str| {
            json!({
                "metadata": { "name": name, "uid": format!("queue-{name}") },
                "spec": { "resourceGroups": [{ "flavors": [{ "name": "main", "resources": [
                    { "name": resource, "nominalQuota": "4" }
                ] }] }] },
                "status": { "pendingWorkloads": 3, "conditions": [{ "type": "Active", "status": "True" }] }
            })
        };
        let workload = |namespace: &str, name: &str, owner: Option<(&str, &str)>, count: Value| {
            let owners = owner.map(|(kind, name)| {
                json!({ "apiVersion": "v1", "kind": kind, "name": name, "uid": format!("pod-{name}"), "controller": true })
            });
            let container = json!({ "name": "main", "resources": { "requests": count } });
            json!({
                "metadata": {
                    "name": name, "namespace": namespace, "uid": format!("workload-{name}"),
                    "ownerReferences": owners.into_iter().collect::<Vec<_>>()
                },
                "spec": { "queueName": "team-a", "podSets": [
                    { "count": 2, "template": { "spec": { "containers": [container] } } }
                ] },
                "status": { "conditions": [
                    { "type": "QuotaReserved", "status": "False", "reason": "Pending", "message": "not enough quota" }
                ] }
            })
        };
        let local_queue = |namespace: &str, name: &str, cluster_queue: &str| {
            json!({
                "metadata": { "name": name, "namespace": namespace, "uid": format!("{namespace}-{name}") },
                "spec": { "clusterQueue": cluster_queue }
            })
        };
        // Kueue makes each Pod of a group an owner
        let mut group = workload("ai", "group", Some(("Pod", "gone")), gpus("1"));
        let second =
            json!({ "apiVersion": "v1", "kind": "Pod", "name": "member", "uid": "pod-member" });
        group["metadata"]["ownerReferences"]
            .as_array_mut()
            .unwrap()
            .push(second);
        let mut running = workload("ai", "running", None, gpus("1"));
        running["status"] = json!({ "conditions": [{ "type": "Admitted", "status": "True" }] });
        let cluster = |denied| Cluster {
            queues: Some(vec![
                queue("web", "cpu"),
                queue("research", "nvidia.com/gpu"),
                queue("art", "amd.com/gpu"),
            ]),
            local_queues: Some(vec![
                local_queue("payments", "before-a", "web"),
                local_queue("payments", "team-a", "research"),
                local_queue("payments", "team-b", "web"),
                local_queue("ai", "team-a", "art"),
            ]),
            queued: Some(vec![
                workload("payments", "job-train", Some(("Job", "train")), gpus("2")),
                workload("ai", "pod-notebook", Some(("Pod", "notebook")), gpus("1")),
                workload(
                    "ai",
                    "job-report",
                    Some(("Job", "report")),
                    json!({ "cpu": "1" }),
                ),
                workload("ai", "bare", None, gpus("1")),
                group.clone(),
                running.clone(),
            ]),
            denied,
            ..gpu_cluster(vec![
                waiting("ai", "member", "1", "SchedulingGated"),
                waiting("ai", "notebook", "1", "SchedulingGated"),
            ])
        };
        let connected = cluster(vec![]).connect().await;
        let overview = connected.overview(&NamespaceScope::AllNamespaces).await;
        let queues: Vec<_> = overview.queues.iter().map(|q| &q.target.name).collect();
        assert_eq!(queues, ["art", "research"]);
        assert_eq!(overview.queues[0].status_label, "Active");
        assert_eq!(overview.queues[0].facts.quotas[0].quota, Some(4));
        let queued: Vec<_> = overview
            .queued
            .iter()
            .map(|w| {
                (
                    w.target.name.as_str(),
                    w.owner.as_deref(),
                    w.cluster_queue.as_deref(),
                    w.requests["nvidia.com/gpu"],
                )
            })
            .collect();
        assert_eq!(
            queued,
            [
                ("bare", None, Some("art"), 2),
                ("job-train", Some("Job train"), Some("research"), 4)
            ]
        );
        assert_eq!(
            overview.queued[0].reason.as_deref(),
            Some("not enough quota")
        );
        for pod in &overview.waiting {
            assert_eq!(
                pod.unscheduled_reason.as_deref(),
                Some("Waits in queue art (through the local queue team-a). not enough quota"),
                "{}",
                pod.target.name
            );
        }
        assert_eq!(overview.waiting.len(), 2);
        assert!(overview.unread.is_empty());

        // The queues belong to no namespace, what waits in them does
        let ai = NamespaceScope::Single {
            namespace: "ai".into(),
        };
        connected.overview(&ai).await;
        let requests = connected.requests.lock().unwrap().clone();
        let of_kueue = requests.iter().filter(|r| r.contains("kueue"));
        let of_kueue: BTreeSet<_> = of_kueue.map(String::as_str).collect();
        let base = "/apis/kueue.x-k8s.io/v1beta2";
        let expected = [
            "clusterqueues",
            "localqueues",
            "namespaces/ai/localqueues",
            "namespaces/ai/workloads",
            "workloads",
        ];
        assert_eq!(
            of_kueue,
            expected
                .iter()
                .map(|path| format!("{base}/{path}"))
                .collect::<Vec<_>>()
                .iter()
                .map(String::as_str)
                .collect()
        );

        for (path, kind) in [
            ("/apis/kueue.x-k8s.io/v1beta2/clusterqueues", "ClusterQueue"),
            ("/apis/kueue.x-k8s.io/v1beta2/localqueues", "LocalQueue"),
            ("/apis/kueue.x-k8s.io/v1beta2/workloads", "Workload"),
        ] {
            let connected = cluster(vec![path]).connect().await;
            let overview = connected.overview(&NamespaceScope::AllNamespaces).await;
            let unread: Vec<_> = overview.unread.iter().map(|u| &u.resource).collect();
            assert_eq!(unread, [kind]);
            if kind == "LocalQueue" {
                assert_eq!(overview.queued[0].queue.as_deref(), Some("team-a"));
                assert_eq!(overview.queued[0].cluster_queue, None);
                let pod = overview.waiting[0].unscheduled_reason.as_deref();
                assert_eq!(
                    pod,
                    Some("Waits in the local queue team-a. not enough quota")
                );
            }
        }
    }

    #[test]
    fn reads_only_the_queues_of_kueue() {
        for (group, kind, expected) in [
            ("kueue.x-k8s.io", "ClusterQueue", true),
            ("kueue.x-k8s.io", "ResourceFlavor", false),
            ("example.com", "Workload", false),
        ] {
            let descriptor = ApiResourceDescriptor {
                group: group.into(),
                version: "v1".into(),
                api_version: format!("{group}/v1"),
                kind: kind.into(),
                plural: String::new(),
                namespaced: true,
                verbs: Vec::new(),
                is_crd: true,
                category: String::new(),
                printer_columns: Vec::new(),
            };
            assert_eq!(is_queueing(&descriptor), expected, "{group} {kind}");
        }
    }

    #[tokio::test]
    async fn the_demo_shows_a_job_that_waits_in_a_queue() {
        let engine = WackOpsEngine::new_for_test();
        let context = engine.enable_demo_mode().await[0].id.clone();
        let all = NamespaceScope::AllNamespaces;
        let overview = engine.get_gpu_overview(&context, Generation(0), &all).await;
        let overview = overview.data.unwrap();
        let queued = &overview.queued[0];
        assert_eq!(queued.target.name, "job-evaluate-7d2f1");
        let cluster_queue = queued.cluster_queue.as_deref();
        assert_eq!(cluster_queue, Some(&*overview.queues[0].target.name));
    }

    #[tokio::test]
    async fn shows_who_holds_the_gpu_and_how_the_model_started() {
        let mut gateway = pod("gateway", "litellm-0", "cpu-1", json!({}));
        gateway["spec"]["containers"][0]["image"] =
            json!("docker.litellm.ai/berriai/litellm:1.115.1");
        // Ready again after a short loss, long after its start
        gateway["status"]["conditions"][0]["lastTransitionTime"] = json!("2026-12-26T16:23:32Z");
        let mut validator = pod(
            "gpu-operator",
            "validator",
            "gpu-1",
            json!({ "nvidia.com/gpu": "1" }),
        );
        validator["status"]["phase"] = json!("Succeeded");
        let connected = Cluster {
            nodes: vec![
                node("cpu-1", json!({ "cpu": "4" }), json!({})),
                node("gpu-1", json!({ "cpu": "16", "nvidia.com/gpu": "1" }), rtx_labels()),
            ],
            pods: vec![
                gateway,
                validator,
                predictor("chat", "gpu-1"),
                daemon_pod("plugin-x", "nvidia-device-plugin-daemonset", "gpu-1"),
                daemon_pod("nfd-x", "gpu-operator-node-feature-discovery-worker", "gpu-1"),
                pod("shop", "web-0", "cpu-1", json!({})),
            ],
            services: Some(vec![service(
                "chat",
                json!({
                    "conditions": [{ "type": "Ready", "status": "True" }, { "type": "Stopped", "status": "False" }],
                    "modelStatus": {
                        "states": { "activeModelState": "Loaded", "targetModelState": "Loaded" },
                        "transitionStatus": "UpToDate",
                        "lastFailureInfo": { "reason": "ModelLoadFailed", "exitCode": 139 }
                    }
                }),
            )]),
            ..Default::default()
        }
        .connect()
        .await;
        let overview = connected.overview(&NamespaceScope::AllNamespaces).await;

        let totals = GpuTotals {
            allocatable: 1,
            requested: Some(1),
            largest_free: Some(0),
            free_shares: Some(0),
        };
        assert_eq!(overview.totals, Some(totals));
        assert!(overview.unread.is_empty() && overview.waiting.is_empty());

        let [gpu] = overview.nodes.as_slice() else {
            panic!("only one node has a GPU")
        };
        assert_eq!(gpu.model.as_deref(), Some("NVIDIA GeForce RTX 4090"));
        assert_eq!((gpu.memory_mib, gpu.gpu_count), (Some(24564), Some(1)));
        assert_eq!(gpu.sharing, Some(GpuSharing::Exclusive));
        assert_eq!(gpu.driver_version.as_deref(), Some("615.71.09"));
        let [holder] = gpu.pods.as_slice() else {
            panic!("the finished Pod no longer holds the GPU")
        };
        assert_eq!(holder.service.as_deref(), Some("chat"));
        assert!(holder.ready);
        let roles: Vec<&str> = gpu.platform.iter().map(|p| p.role.as_str()).collect();
        assert_eq!(roles, ["Device plugin"]);

        let names: Vec<&str> = overview
            .workloads
            .iter()
            .map(|w| w.target.name.as_str())
            .collect();
        assert_eq!(names, ["chat", "litellm-0"]);
        let gateway = workload(&overview, "litellm-0");
        assert_eq!(gateway.server.as_deref(), Some("LiteLLM"));
        let start = &gateway.pods.as_ref().unwrap().start[0];
        assert_eq!((start.state, start.seconds), (StartStepState::Done, None));
        let chat = workload(&overview, "chat");
        assert_eq!(chat.status_label, "Ready");
        assert_eq!(
            chat.load_failure, None,
            "the model recovered from its last failure"
        );
        assert_eq!(chat.server.as_deref(), Some("llama.cpp"));
        let pods = chat.pods.as_ref().unwrap();
        assert_eq!((pods.ready, pods.total, pods.gpus), (1, 1, 1));
        assert_eq!(pods.runtime_class.as_deref(), Some("nvidia-cdi"));
        let done = |kind, container: &str, seconds, exit_code| StartStep {
            kind,
            container: container.into(),
            state: StartStepState::Done,
            seconds: Some(seconds),
            exit_code,
        };
        assert_eq!(
            pods.start,
            [
                done(
                    StartStepKind::ModelFiles,
                    "stage-model-artifact",
                    67,
                    Some(0)
                ),
                done(
                    StartStepKind::ModelFiles,
                    "stage-mmproj-artifact",
                    3,
                    Some(0)
                ),
                done(StartStepKind::Load, "main", 20, None),
            ]
        );

        let home = connected
            .engine
            .build_home_overview(
                &connected.context,
                connected.generation,
                &NamespaceScope::AllNamespaces,
            )
            .await;
        let expected = GpuSummary {
            totals: Some(totals),
            gpu_nodes: overview.nodes.len(),
            units: vec![GpuUnit::Gpu],
            waiting: Some(WaitingGpuPods { pods: 0, gpus: 0 }),
            services: Some(AiServiceCount { total: 1, ready: 1 }),
        };
        assert_eq!(home.gpus, Some(expected));
    }

    #[tokio::test]
    async fn a_cluster_without_gpus_gets_no_failing_request_and_an_empty_overview() {
        let connected = Cluster {
            nodes: vec![node("cpu-1", json!({ "cpu": "4" }), json!({}))],
            pods: vec![pod("shop", "web-0", "cpu-1", json!({}))],
            ..Default::default()
        }
        .connect()
        .await;
        let overview = connected.overview(&NamespaceScope::AllNamespaces).await;
        assert!(overview.nodes.is_empty() && overview.workloads.is_empty());
        assert!(overview.unread.is_empty());
        assert_eq!(overview.totals.unwrap().allocatable, 0);
        assert_eq!(
            *connected.failed_requests.lock().unwrap(),
            Vec::<String>::new()
        );
    }

    #[tokio::test]
    async fn gpu_use_is_unknown_without_access_to_all_pods() {
        let payments = NamespaceScope::Single {
            namespace: "payments".into(),
        };
        let cluster = |denied| Cluster {
            nodes: vec![node("gpu-1", json!({ "nvidia.com/gpu": "4" }), json!({}))],
            pods: vec![
                pod(
                    "payments",
                    "mine",
                    "gpu-1",
                    json!({ "nvidia.com/gpu": "1" }),
                ),
                pod("other", "theirs", "gpu-1", json!({ "nvidia.com/gpu": "2" })),
            ],
            services: Some(Vec::new()),
            denied,
            ..Default::default()
        };

        // The use of a node counts all namespaces, and the workloads only the one in scope
        let overview = cluster(vec![]).connect().await.overview(&payments).await;
        assert_eq!(overview.totals.unwrap().requested, Some(3));
        assert_eq!(overview.totals.unwrap().largest_free, Some(1));
        assert_eq!(overview.nodes[0].pods.len(), 2);
        assert_eq!(overview.workloads.len(), 1);

        let denied = vec![
            "/api/v1/pods",
            "/apis/serving.kserve.io/v1beta1/namespaces/payments/inferenceservices",
        ];
        let connected = cluster(denied).connect().await;
        let overview = connected.overview(&payments).await;
        let totals = overview.totals.unwrap();
        assert_eq!(
            (totals.allocatable, totals.requested, totals.largest_free),
            (4, None, None)
        );
        assert_eq!(overview.nodes[0].slots[0].requested, None);
        assert_eq!(overview.workloads[0].target.name, "mine");
        let unread: Vec<&str> = overview
            .unread
            .iter()
            .map(|u| u.resource.as_str())
            .collect();
        assert_eq!(unread, ["Pods in other namespaces", "InferenceService"]);
        assert!(!overview.pods_complete && !overview.services_complete);

        let overview = cluster(vec!["/api/v1/nodes"])
            .connect()
            .await
            .overview(&payments)
            .await;
        assert_eq!(overview.totals, None);
        assert_eq!(overview.unread[0].resource, "Nodes");
        assert_eq!(overview.workloads.len(), 1);
    }

    #[tokio::test]
    async fn finds_pods_that_wait_for_a_gpu_and_ones_that_waste_it() {
        let mut waiting = pod("ai", "waiting", "", json!({ "nvidia.com/gpu": "2" }));
        waiting["spec"]["nodeName"] = Value::Null;
        waiting["status"] = json!({ "phase": "Pending", "conditions": [{
            "type": "PodScheduled", "status": "False", "reason": "Unschedulable",
            "message": "0/2 nodes are available: 2 Insufficient nvidia.com/gpu."
        }]});
        let mut crashing = pod("ai", "crashing", "gpu-1", json!({ "nvidia.com/gpu": "1" }));
        crashing["spec"]["containers"][0]["image"] = json!("vllm/vllm-openai:v1");
        crashing["status"] = json!({ "phase": "Running", "containerStatuses": [{
            "name": "main", "ready": false, "restartCount": 7,
            "state": { "waiting": { "reason": "CrashLoopBackOff" } },
            "lastState": { "terminated": { "exitCode": 137, "reason": "OOMKilled" } }
        }]});
        let mut cordoned = node("gpu-2", json!({ "nvidia.com/gpu": "8" }), json!({}));
        cordoned["spec"] = json!({ "unschedulable": true });
        let overview = Cluster {
            nodes: vec![
                node("gpu-1", json!({ "nvidia.com/gpu": "2" }), json!({})),
                cordoned,
            ],
            pods: vec![waiting, crashing],
            ..Default::default()
        }
        .overview()
        .await;

        let totals = overview.totals.unwrap();
        assert_eq!((totals.allocatable, totals.requested), (10, Some(1)));
        assert_eq!(
            totals.largest_free,
            Some(1),
            "no new Pod can start on a cordoned node"
        );
        assert_eq!(overview.waiting.len(), 1);
        assert_eq!(
            overview.waiting[0].unscheduled_reason.as_deref(),
            Some("0/2 nodes are available: 2 Insufficient nvidia.com/gpu.")
        );
        let holder = &overview.nodes[0].pods[0];
        assert!(!holder.ready);
        assert_eq!(holder.status_label, "CrashLoopBackOff");
        let load = &workload(&overview, "crashing").pods.as_ref().unwrap().start[0];
        assert_eq!(
            (load.state, load.exit_code),
            (StartStepState::Failed, Some(137))
        );
    }

    #[tokio::test]
    async fn reads_shared_partitioned_and_other_vendors_gpus() {
        let mut lost = node(
            "lost",
            json!({}),
            json!({ "nvidia.com/gpu.present": "true" }),
        );
        lost["status"]["capacity"] = json!({ "nvidia.com/gpu": "2" });
        let overview = Cluster {
            nodes: vec![
                node("amd", json!({ "amd.com/gpu": "8" }), json!({
                    "amd.com/gpu.product-name": "AMD_Instinct_MI300X", "amd.com/gpu.vram": "192G"
                })),
                node("intel", json!({ "gpu.intel.com/i915": "1" }), json!({})),
                lost,
                node("mig", json!({ "nvidia.com/gpu": "0", "nvidia.com/mig-1g.10gb": "3", "nvidia.com/mig-3g.40gb": "1" }), json!({
                    "nvidia.com/gpu.product": "NVIDIA-H100-80GB-HBM3", "nvidia.com/gpu.sharing-strategy": "none"
                })),
                node("shared", json!({ "nvidia.com/gpu": "4" }), json!({
                    "nvidia.com/gpu.product": "Tesla-T4-SHARED", "nvidia.com/gpu.count": "1",
                    "nvidia.com/gpu.replicas": "4", "nvidia.com/gpu.sharing-strategy": "time-slicing"
                })),
                node("unplugged", json!({}), json!({ "nvidia.com/gpu.present": "true" })),
            ],
            pods: vec![pod("ai", "slice", "mig", json!({ "nvidia.com/mig-1g.10gb": "1" }))],
            ..Default::default()
        }
        .overview()
        .await;
        let found = |name: &str| gpu_node(&overview, name);

        let amd = found("amd");
        assert_eq!(amd.model.as_deref(), Some("AMD Instinct MI300X"));
        assert_eq!((amd.memory_mib, amd.sharing), (Some(192 * 1024), None));
        assert_eq!(found("intel").slots[0].allocatable, 1);
        let mig = found("mig");
        assert_eq!(mig.sharing, Some(GpuSharing::Mig));
        let slots: Vec<_> = mig
            .slots
            .iter()
            .map(|s| (s.resource.as_str(), s.allocatable, s.requested))
            .collect();
        assert_eq!(
            slots,
            [
                ("nvidia.com/mig-1g.10gb", 3, Some(1)),
                ("nvidia.com/mig-3g.40gb", 1, Some(0))
            ]
        );
        let shared = found("shared");
        assert_eq!(shared.model.as_deref(), Some("Tesla T4"));
        assert_eq!(shared.sharing, Some(GpuSharing::TimeSlicing));
        assert_eq!(
            (shared.gpu_count, shared.slots[0].allocatable),
            (Some(1), 4)
        );
        let lost = &found("lost").slots[0];
        assert_eq!((lost.capacity, lost.allocatable), (2, 0));
        assert!(found("unplugged").slots.is_empty());
    }

    #[tokio::test]
    async fn pods_keep_their_gpus_while_the_device_plugin_is_down() {
        // The kubelet sets the count to 0 when the device plugin is gone
        let overview = Cluster {
            nodes: vec![node("gpu-1", json!({ "nvidia.com/gpu": "0" }), json!({}))],
            pods: vec![pod(
                "ai",
                "trainer",
                "gpu-1",
                json!({ "nvidia.com/gpu": "1" }),
            )],
            ..Default::default()
        }
        .overview()
        .await;
        let gpu = gpu_node(&overview, "gpu-1");
        assert_eq!(gpu.pods[0].target.name, "trainer");
        assert_eq!(
            (gpu.slots[0].capacity, gpu.slots[0].requested),
            (0, Some(1))
        );
        let totals = overview.totals.unwrap();
        assert_eq!((totals.allocatable, totals.requested), (0, Some(1)));
        assert_eq!(totals.largest_free, Some(0));
    }

    #[test]
    fn the_gpu_software_of_the_demo_cluster_is_healthy() {
        let demo = crate::demo::DemoCluster::primary();
        let readings = demo.gpu_readings();
        let (pods, others): (Vec<_>, Vec<_>) = demo
            .resources
            .into_iter()
            .partition(|r| r.resource_ref.kind == "Pod");
        let nodes: Vec<_> = others
            .into_iter()
            .filter(|r| r.resource_ref.kind == "Node")
            .collect();
        let overview =
            build_gpu_overview(Some(&nodes), PodsRead::AllNamespaces(&pods), &[], |_| true);
        let software = &overview.nodes[0].platform;
        let health: Vec<_> = software
            .iter()
            .map(|p| (p.role.as_str(), p.health))
            .collect();
        assert_eq!(
            health,
            [
                ("Device plugin", HealthStatus::Healthy),
                ("Metrics exporter", HealthStatus::Healthy),
            ]
        );
        let known: Vec<String> = pods
            .iter()
            .map(|p| {
                let namespace = p.resource_ref.namespace.as_deref().unwrap();
                format!("{namespace}/{}", p.resource_ref.name)
            })
            .collect();
        let used = readings[0].gpus.iter().flat_map(|gpu| &gpu.pods);
        for pod in used.chain([&readings[0].exporter]) {
            assert!(known.contains(pod), "{pod} is not in {known:?}");
        }
    }

    #[tokio::test]
    async fn pods_on_a_dead_node_do_not_count_as_ready() {
        // The node no longer reports, so the containers keep their last state
        let mut lost = predictor("chat", "gpu-1");
        lost["status"]["conditions"][0]["status"] = json!("False");
        let mut plugin = daemon_pod("plugin", "nvidia-device-plugin", "gpu-1");
        plugin["status"]["conditions"][0]["status"] = json!("False");
        let overview = Cluster {
            nodes: vec![node("gpu-1", json!({ "nvidia.com/gpu": "1" }), json!({}))],
            pods: vec![lost, plugin],
            ..Default::default()
        }
        .overview()
        .await;
        assert!(!overview.nodes[0].pods[0].ready);
        assert_eq!(overview.nodes[0].platform[0].health, HealthStatus::Warning);
        let row = &overview.workloads[0];
        assert_eq!(row.pods.as_ref().unwrap().ready, 0);
        assert_eq!(row.status_label, "Running");
        assert_eq!(row.health, HealthStatus::Warning);
    }

    #[tokio::test]
    async fn shares_and_partitions_do_not_count_as_free_gpus() {
        let overview = Cluster {
            nodes: vec![
                node("gke", json!({ "nvidia.com/gpu": "16" }), json!({
                    "cloud.google.com/gke-accelerator": "nvidia-tesla-t4",
                    "cloud.google.com/gke-gpu-sharing-strategy": "time-sharing",
                    "cloud.google.com/gke-max-shared-clients-per-gpu": "8"
                })),
                node("split", json!({ "nvidia.com/gpu": "56" }), json!({
                    "nvidia.com/gpu.product": "NVIDIA-A100-SXM4-40GB-MIG-1g.5gb",
                    "nvidia.com/gpu.count": "56", "nvidia.com/gpu.memory": "4864",
                    "nvidia.com/mig.strategy": "single"
                })),
                node("partly-split", json!({ "nvidia.com/gpu": "2", "nvidia.com/mig-1g.10gb": "7" }), json!({
                    "nvidia.com/gpu.product": "NVIDIA-H100-80GB-HBM3", "nvidia.com/gpu.count": "3"
                })),
                node("amd", json!({ "amd.com/cpx_nps4": "8" }), json!({})),
                node("renamed", json!({ "nvidia.com/gpu.shared": "10" }), json!({})),
            ],
            ..Default::default()
        }
        .overview()
        .await;

        let gke = gpu_node(&overview, "gke");
        assert_eq!(gke.sharing, Some(GpuSharing::TimeSlicing));
        assert_eq!(
            (gke.gpu_count, gke.slots[0].unit),
            (Some(2), GpuUnit::Share)
        );
        let split = gpu_node(&overview, "split");
        assert_eq!(split.sharing, Some(GpuSharing::Mig));
        assert_eq!(
            (split.gpu_count, split.slots[0].unit),
            (None, GpuUnit::Partition)
        );
        let units: Vec<_> = gpu_node(&overview, "partly-split")
            .slots
            .iter()
            .map(|s| s.unit)
            .collect();
        assert_eq!(units, [GpuUnit::Gpu, GpuUnit::Partition]);
        let amd = gpu_node(&overview, "amd");
        assert_eq!((amd.slots[0].unit, amd.sharing), (GpuUnit::Partition, None));
        let totals = overview.totals.unwrap();
        assert_eq!(
            (totals.largest_free, totals.free_shares),
            (Some(2), Some(16 + 56 + 7 + 8 + 10))
        );
    }

    #[tokio::test]
    async fn reads_the_state_of_ray_clusters_and_nim_services() {
        let state = |name: &str, state: &str| service(name, json!({ "state": state }));
        let overview = Cluster {
            ray_clusters: Some(vec![
                state("ray-ok", "ready"),
                state("ray-bad", "failed"),
                state("ray-off", "suspended"),
            ]),
            nim_services: Some(vec![
                state("nim-ok", "Ready"),
                state("nim-bad", "NotReady"),
                state("nim-new", "Pending"),
            ]),
            ..Default::default()
        }
        .overview()
        .await;
        for (name, health) in [
            ("ray-ok", HealthStatus::Healthy),
            ("ray-bad", HealthStatus::Danger),
            ("ray-off", HealthStatus::Info),
            ("nim-ok", HealthStatus::Healthy),
            ("nim-bad", HealthStatus::Danger),
            ("nim-new", HealthStatus::Warning),
        ] {
            assert_eq!(workload(&overview, name).health, health, "{name}");
        }
    }

    #[tokio::test]
    async fn names_the_gpu_software_and_ignores_sidecars_in_the_start() {
        let mut served = predictor("chat", "gpu-1");
        let agent = json!({ "name": "model-agent", "restartPolicy": "Always" });
        let init = served["spec"]["initContainers"].as_array_mut().unwrap();
        init.push(agent);
        let overview = Cluster {
            nodes: vec![node("gpu-1", json!({ "nvidia.com/gpu": "1" }), json!({}))],
            pods: vec![
                served,
                daemon_pod("a", "nvidia-device-plugin", "gpu-1"),
                daemon_pod("b", "nvidia-device-plugin-gpu-feature-discovery", "gpu-1"),
                daemon_pod("c", "nvidia-device-plugin-mps-control-daemon", "gpu-1"),
            ],
            ..Default::default()
        }
        .overview()
        .await;
        let roles: Vec<&str> = overview.nodes[0]
            .platform
            .iter()
            .map(|p| p.role.as_str())
            .collect();
        assert_eq!(roles, ["Device plugin", "Feature discovery", "MPS"]);
        let start = &overview.workloads[0].pods.as_ref().unwrap().start;
        let steps: Vec<&str> = start.iter().map(|s| s.container.as_str()).collect();
        assert_eq!(
            steps,
            ["stage-model-artifact", "stage-mmproj-artifact", "main"]
        );
    }

    #[tokio::test]
    async fn counts_init_containers_and_sidecars_like_the_scheduler() {
        let gpus = |count: &str| json!({ "limits": { "nvidia.com/gpu": count } });
        let mut big_init = pod("ai", "big-init", "gpu-1", json!({ "nvidia.com/gpu": "1" }));
        big_init["spec"]["initContainers"] = json!([{ "name": "compile", "resources": gpus("2") }]);
        let mut sidecar = pod("ai", "sidecar", "gpu-1", json!({ "nvidia.com/gpu": "1" }));
        sidecar["spec"]["initContainers"] = json!([
            { "name": "encoder", "restartPolicy": "Always", "resources": gpus("1") },
            { "name": "check", "resources": gpus("1") }
        ]);
        let overview = Cluster {
            nodes: vec![node("gpu-1", json!({ "nvidia.com/gpu": "8" }), json!({}))],
            pods: vec![big_init, sidecar],
            ..Default::default()
        }
        .overview()
        .await;
        let held: Vec<i64> = overview.nodes[0].pods.iter().map(|p| p.gpus).collect();
        assert_eq!(held, [2, 2]);
    }

    #[tokio::test]
    async fn separates_services_that_fail_from_ones_that_are_stopped() {
        let mut failing = predictor("broken", "gpu-1");
        failing["status"] = json!({ "phase": "Pending", "initContainerStatuses": [{
            "name": "stage-model-artifact", "restartCount": 2,
            "state": { "waiting": { "reason": "CrashLoopBackOff" } },
            "lastState": { "terminated": { "exitCode": 22 } }
        }]});
        let loading = |service: &str, last_state: Value| {
            let started = (chrono::Utc::now() - chrono::Duration::seconds(40)).to_rfc3339();
            let mut pod = predictor(service, "gpu-1");
            pod["status"]["conditions"] = json!([{ "type": "Ready", "status": "False" }]);
            pod["status"]["containerStatuses"] = json!([{
                "name": "main", "ready": false, "restartCount": 0, "lastState": last_state,
                "state": { "running": { "startedAt": started } }
            }]);
            pod
        };
        let not_ready = json!({ "conditions": [{ "type": "Ready", "status": "False" }] });
        let crashed = json!({ "terminated": { "exitCode": 137 } });
        // Istio can put its proxy before the model server
        let mut behind_proxy = loading("behind-proxy", json!({}));
        let proxy = json!({ "name": "istio-proxy", "image": "istio/proxyv2:1" });
        let spec = behind_proxy["spec"]["containers"].as_array_mut().unwrap();
        spec.insert(0, proxy);
        let started = behind_proxy["status"]["containerStatuses"][0]["state"].clone();
        behind_proxy["status"]["containerStatuses"] = json!([
            { "name": "istio-proxy", "ready": true, "restartCount": 0, "state": started },
            { "name": "main", "ready": false, "restartCount": 4, "lastState": crashed.clone(),
              "state": { "waiting": { "reason": "CrashLoopBackOff" } } }
        ]);
        // Served at first, and its readiness check fails since 10 seconds
        let mut broke = loading("broke", json!({}));
        broke["status"]["conditions"][0]["lastTransitionTime"] =
            json!((chrono::Utc::now() - chrono::Duration::seconds(10)).to_rfc3339());
        // Next to the one that broke, one replica loads and one still copies its files
        let sibling = |mut pod: Value, name: &str| {
            pod["metadata"]["name"] = json!(name);
            pod["metadata"]["uid"] = json!(name);
            pod
        };
        let broke_loading = sibling(loading("broke", json!({})), "broke-predictor-1");
        let mut broke_copying = sibling(loading("broke", json!({})), "broke-predictor-2");
        let started = broke_copying["status"]["containerStatuses"][0]["state"].clone();
        broke_copying["status"]["initContainerStatuses"] = json!([{ "name": "stage-model-artifact", "ready": false, "restartCount": 0, "state": started }]);
        broke_copying["status"]["containerStatuses"] = json!([]);
        let mut ready_sibling = predictor("scaling", "gpu-1");
        ready_sibling["metadata"]["name"] = json!("scaling-predictor-1");
        ready_sibling["metadata"]["uid"] = json!("pod-scaling-1");
        let mut failed_sibling = loading("mixed", crashed.clone());
        failed_sibling["metadata"]["name"] = json!("mixed-predictor-1");
        failed_sibling["metadata"]["uid"] = json!("pod-mixed-1");
        let overview = Cluster {
            nodes: vec![node("gpu-1", json!({ "nvidia.com/gpu": "3" }), json!({}))],
            pods: vec![
                failing,
                loading("loading", json!({})),
                loading("crashing", crashed.clone()),
                behind_proxy,
                loading("mixed", json!({})),
                failed_sibling,
                broke,
                broke_loading,
                broke_copying,
                loading("scaling", json!({})),
                ready_sibling,
            ],
            services: Some(vec![
                service("loading", not_ready.clone()),
                service("crashing", not_ready.clone()),
                service("behind-proxy", not_ready.clone()),
                service("mixed", not_ready.clone()),
                service("broke", not_ready.clone()),
                service("scaling", not_ready),
                service("broken", json!({
                    "conditions": [{ "type": "Ready", "status": "False" }],
                    "modelStatus": {
                        "states": { "activeModelState": "", "targetModelState": "FailedToLoad" },
                        "transitionStatus": "BlockedByFailedLoad",
                        "lastFailureInfo": { "reason": "ModelLoadFailed", "exitCode": 22 }
                    }
                })),
                service("paused", json!({ "conditions": [
                    { "type": "Ready", "status": "False" }, { "type": "Stopped", "status": "True" }
                ]})),
            ]),
            ..Default::default()
        }
        .overview()
        .await;
        let broken = workload(&overview, "broken");
        assert_eq!(
            broken.load_failure.as_deref(),
            Some("ModelLoadFailed (exit code 22)")
        );
        let states: Vec<_> = broken
            .pods
            .as_ref()
            .unwrap()
            .start
            .iter()
            .map(|s| (s.state, s.exit_code))
            .collect();
        assert_eq!(
            states,
            [
                (StartStepState::Failed, Some(22)),
                (StartStepState::Waiting, None),
                (StartStepState::Waiting, None),
            ]
        );
        assert_eq!(workload(&overview, "loading").status_label, "Starting");
        let crashing = workload(&overview, "crashing");
        assert_eq!(crashing.status_label, "Not Ready");
        let load = crashing.pods.as_ref().unwrap().start.last().unwrap();
        assert_eq!(
            (load.state, load.exit_code),
            (StartStepState::Running, Some(137))
        );
        let behind_proxy = workload(&overview, "behind-proxy");
        assert_eq!(behind_proxy.status_label, "Not Ready");
        let load = behind_proxy.pods.as_ref().unwrap().start.last().unwrap();
        assert_eq!(
            (load.container.as_str(), load.state, load.exit_code),
            ("main", StartStepState::Failed, Some(137))
        );
        assert_eq!(workload(&overview, "mixed").status_label, "Not Ready");
        let broke = workload(&overview, "broke");
        assert_eq!(broke.status_label, "Not Ready");
        let load = broke.pods.as_ref().unwrap().start.last().unwrap();
        assert_eq!(load.state, StartStepState::LostReady);
        assert!((10..20).contains(&load.seconds.unwrap()));
        assert_eq!(workload(&overview, "scaling").status_label, "Not Ready");
        let paused = workload(&overview, "paused");
        assert_eq!(
            (paused.status_label.as_str(), paused.health),
            ("Stopped", HealthStatus::Info)
        );
        assert_eq!(paused.pods.as_ref().unwrap().total, 0);
    }

    fn exporter_pod(name: &str, node: &str, labels: Value) -> Value {
        let mut pod = pod("gpu-operator", name, node, json!({}));
        pod["metadata"]["labels"] = labels;
        pod["spec"]["containers"][0]["image"] = json!("nvcr.io/nvidia/k8s/dcgm-exporter:4.7.0");
        pod
    }

    fn metrics(gpu: &str, temperature: i64, repair_failed: i64) -> String {
        format!(
            "DCGM_FI_DEV_GPU_TEMP_CELSIUS{{gpu=\"{gpu}\",UUID=\"GPU-{gpu}\"}} {temperature}\n\
             DCGM_FI_DEV_ROW_REMAP_FAILED{{gpu=\"{gpu}\",UUID=\"GPU-{gpu}\"}} {repair_failed}\n"
        )
    }

    fn cluster_with_exporters() -> Cluster {
        let operator = json!({ "app": "nvidia-dcgm-exporter" });
        let chart = json!({ "app.kubernetes.io/name": "dcgm-exporter" });
        let mut on_dead_node = exporter_pod("lost", "gpu-4", operator.clone());
        on_dead_node["status"]["conditions"][0]["status"] = json!("False");
        Cluster {
            nodes: vec![
                node("gpu-1", json!({ "nvidia.com/gpu": "1" }), json!({})),
                node("gpu-2", json!({ "nvidia.com/gpu": "1" }), json!({})),
            ],
            pods: vec![
                exporter_pod("first", "gpu-1", operator.clone()),
                exporter_pod("second", "gpu-2", chart),
                exporter_pod("silent", "gpu-3", operator),
                on_dead_node,
            ],
            metrics: HashMap::from([
                ("first", metrics("0", 61, 0)),
                ("second", metrics("3", 44, 1)),
            ]),
            ..Default::default()
        }
    }

    impl Connected {
        async fn live(&self) -> ScopedResponse<GpuLive> {
            self.requests.lock().unwrap().clear();
            self.engine
                .get_gpu_live(&self.context, self.generation, None)
                .await
        }
    }

    #[tokio::test]
    async fn reads_every_exporter_once_the_user_turns_it_on() {
        let cluster = cluster_with_exporters().connect().await;
        let off = cluster.live().await.data.unwrap();
        assert!(!off.enabled && off.nodes.is_empty());
        assert_eq!(*cluster.requests.lock().unwrap(), Vec::<String>::new());

        cluster.engine.set_gpu_live(&cluster.context, true).unwrap();
        let live = cluster.live().await;
        assert_eq!(live.state, RequestState::Live, "{:?}", live.error);
        let live = live.data.unwrap();
        let found: Vec<_> = live
            .nodes
            .iter()
            .map(|n| {
                let temperature = n.gpus.first().and_then(|g| g.temperature_celsius);
                let error = n.error.as_ref().map(|e| e.code.as_str());
                (n.node.as_str(), temperature, error)
            })
            .collect();
        assert_eq!(
            found,
            [
                ("gpu-1", Some(61), None),
                ("gpu-2", Some(44), None),
                ("gpu-3", None, Some("NOT_FOUND")),
                ("gpu-4", None, Some("GPU_EXPORTER_NOT_READY")),
            ]
        );
        let asked = cluster.requests.lock().unwrap().join("\n");
        assert!(!asked.contains("lost:9400"), "{asked}");

        cluster.requests.lock().unwrap().clear();
        let only = cluster
            .engine
            .get_gpu_live(&cluster.context, cluster.generation, Some("gpu-2"))
            .await;
        let only = only.data.unwrap().nodes;
        assert_eq!((only.len(), only[0].node.as_str()), (1, "gpu-2"));
        let asked = cluster.requests.lock().unwrap().clone();
        let lists = asked.iter().filter(|path| path.contains("dcgm-exporter"));
        assert!(
            lists.clone().all(|path| path.ends_with(" on gpu-2")),
            "{asked:?}"
        );
        // Two lists, the access check and the exporter
        assert_eq!((lists.count(), asked.len()), (2, 4), "{asked:?}");

        let scope = NamespaceScope::AllNamespaces;
        let report = cluster
            .engine
            .get_incidents(&cluster.context, cluster.generation, &scope)
            .await;
        let findings = report.data.unwrap().findings;
        let active: Vec<_> = findings
            .iter()
            .filter(|f| f.category == FindingCategory::Incident)
            .map(|f| (f.title.as_str(), f.target.uid.as_str()))
            .collect();
        assert_eq!(
            active,
            [("GPU memory repair failed: Node gpu-2", "node-gpu-2")]
        );
        let home = cluster
            .engine
            .build_home_overview(&cluster.context, cluster.generation, &scope)
            .await;
        assert_eq!(home.incident_count, Some(1));

        cluster
            .engine
            .set_gpu_live(&cluster.context, false)
            .unwrap();
        assert!(!cluster.live().await.data.unwrap().enabled);
    }

    #[tokio::test]
    async fn one_exporter_that_hangs_does_not_hide_a_broken_gpu() {
        let mut cluster = cluster_with_exporters();
        cluster.metrics.insert("first", String::new());
        let cluster = cluster.connect().await;
        cluster.engine.set_gpu_live(&cluster.context, true).unwrap();
        let scope = NamespaceScope::AllNamespaces;
        let (report, home) = tokio::join!(
            cluster
                .engine
                .get_incidents(&cluster.context, cluster.generation, &scope),
            cluster
                .engine
                .build_home_overview(&cluster.context, cluster.generation, &scope),
        );
        let findings = report.data.unwrap().findings;
        let titles: Vec<_> = findings.iter().map(|f| f.title.as_str()).collect();
        assert!(
            titles.contains(&"GPU memory repair failed: Node gpu-2"),
            "{titles:?}"
        );
        assert_eq!(home.incident_count, Some(1));
    }

    #[tokio::test]
    async fn says_why_live_data_cannot_be_read() {
        let mut cluster = cluster_with_exporters();
        cluster.denied = vec!["pods/proxy"];
        let cluster = cluster.connect().await;
        cluster.engine.set_gpu_live(&cluster.context, true).unwrap();
        let live = cluster.live().await.data.unwrap();
        let error = live.nodes[0].error.as_ref().unwrap();
        assert_eq!(error.code, "FORBIDDEN");
        assert!(error.message.contains("pods/proxy"), "{}", error.message);
        let asked = cluster.requests.lock().unwrap().join("\n");
        assert!(!asked.contains(":9400"), "{asked}");

        let mut cluster = cluster_with_exporters();
        cluster.denied = vec!["app%3Dnvidia-dcgm-exporter"];
        let cluster = cluster.connect().await;
        cluster.engine.set_gpu_live(&cluster.context, true).unwrap();
        let live = cluster.live().await;
        assert_eq!(live.state, RequestState::Unauthorized);
        assert!(live.data.unwrap().enabled);
    }

    impl Connected {
        /// The details of an object and, if they say that there is more, of its GPUs.
        async fn details(&self, target: &ResourceRef) -> Option<ScopedResponse<GpuDetails>> {
            let detail = self.engine.get_detail(target, self.generation).await;
            let detail = detail.data.expect("the object is there");
            if !detail.uses_gpu {
                return None;
            }
            self.requests.lock().unwrap().clear();
            let target = &detail.summary.resource_ref;
            Some(self.engine.get_gpu_details(target, self.generation).await)
        }

        fn target(&self, kind: &str, namespace: Option<&str>, name: &str) -> ResourceRef {
            ResourceRef {
                context_id: self.context.clone(),
                api_version: "v1".into(),
                kind: kind.into(),
                plural: format!("{}s", kind.to_lowercase()),
                namespace: namespace.map(String::from),
                name: name.into(),
                uid: String::new(),
                resource_version: None,
            }
        }

        async fn node_details(&self, name: &str) -> GpuDetails {
            let details = self.details(&self.target("Node", None, name)).await;
            details.unwrap().data.unwrap()
        }

        async fn pod_details(&self, namespace: &str, name: &str) -> GpuDetails {
            let target = self.target("Pod", Some(namespace), name);
            self.details(&target).await.unwrap().data.unwrap()
        }
    }

    fn cluster_for_details(denied: Vec<&'static str>) -> Cluster {
        let one = || json!({ "nvidia.com/gpu": "1" });
        let mut cpu_server = pod("ai", "cpu-server", "cpu-1", json!({}));
        cpu_server["spec"]["containers"][0]["image"] = json!("ollama/ollama:0.14");
        let mut ended = pod("ai", "ended", "gpu-1", one());
        ended["status"]["phase"] = json!("Succeeded");
        Cluster {
            nodes: vec![
                node("gpu-1", json!({ "nvidia.com/gpu": "4" }), rtx_labels()),
                node("cpu-1", json!({}), json!({})),
            ],
            pods: vec![
                predictor("chat", "gpu-1"),
                pod("other", "batch", "gpu-1", json!({ "nvidia.com/gpu": "2" })),
                daemon_pod("plugin", "nvidia-device-plugin-daemonset", "gpu-1"),
                pod("ai", "elsewhere", "gpu-9", one()),
                waiting("ai", "queued", "4", "Unschedulable"),
                pod("ai", "web", "cpu-1", json!({})),
                cpu_server,
                ended,
            ],
            denied,
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn details_of_a_node_match_the_gpu_view() {
        let cluster = cluster_for_details(vec![]).connect().await;
        let details = cluster.node_details("gpu-1").await;
        let asked = cluster.requests.lock().unwrap().clone();
        assert_eq!(asked.len(), 2, "{asked:?}");
        assert!(details.unread.is_empty() && details.pod.is_none());

        let node = details.node.unwrap();
        let overview = cluster.overview(&NamespaceScope::AllNamespaces).await;
        let shown = gpu_node(&overview, "gpu-1");
        assert_eq!(node.slots, shown.slots);
        assert_eq!(node.slots[0].requested, Some(3));
        assert_eq!(
            (&node.model, &node.driver_version),
            (&shown.model, &shown.driver_version)
        );
        assert_eq!(node.platform.len(), 1);
        let mut held: Vec<_> = node
            .pods
            .iter()
            .map(|p| (p.target.name.as_str(), p.service.as_deref(), p.gpus))
            .collect();
        held.sort();
        assert_eq!(
            held,
            [("batch", None, 2), ("chat-predictor-0", Some("chat"), 1)]
        );
    }

    #[tokio::test]
    async fn details_of_a_node_say_when_its_pods_are_unknown() {
        let cluster = cluster_for_details(vec!["/api/v1/pods on gpu-1"])
            .connect()
            .await;
        let details = cluster.node_details("gpu-1").await;
        let node = details.node.unwrap();
        assert_eq!(
            (node.slots[0].allocatable, node.slots[0].requested),
            (4, None)
        );
        assert_eq!(details.unread[0].resource, "Pods on this node");
    }

    #[tokio::test]
    async fn details_of_a_pod_show_its_gpus_its_node_and_its_start() {
        let cluster = cluster_for_details(vec![]).connect().await;
        let details = cluster.pod_details("ai", "chat-predictor-0").await;
        let node = details.node.unwrap();
        assert_eq!(node.model.as_deref(), Some("NVIDIA GeForce RTX 4090"));
        assert_eq!(
            node.slots[0].requested, None,
            "who else uses it is not read"
        );
        let pod = details.pod.unwrap();
        assert_eq!(
            (pod.pod.gpus, pod.pod.service.as_deref()),
            (1, Some("chat"))
        );
        assert_eq!(pod.server.as_deref(), Some("llama.cpp"));
        assert_eq!(pod.runtime_class.as_deref(), Some("nvidia-cdi"));
        assert_eq!(pod.start.len(), 3);

        let details = cluster.pod_details("ai", "queued").await;
        assert!(details.node.is_none() && details.unread.is_empty());
        let reason = details.pod.unwrap().pod.unscheduled_reason.unwrap();
        assert!(reason.contains("Insufficient nvidia.com/gpu"), "{reason}");

        let details = cluster.pod_details("ai", "elsewhere").await;
        assert!(details.node.is_none() && details.pod.is_some());
        assert_eq!(details.unread[0].resource, "Node gpu-9");

        let details = cluster.pod_details("ai", "cpu-server").await;
        assert!(details.node.is_none() && details.unread.is_empty());
        assert_eq!(details.pod.unwrap().server.as_deref(), Some("Ollama"));
    }

    #[tokio::test]
    async fn details_of_a_pod_know_what_it_holds_while_the_device_plugin_is_down() {
        let mig = "nvidia.com/mig-1g.10gb";
        let cluster = Cluster {
            nodes: vec![
                node(
                    "mig",
                    json!({ mig: "0" }),
                    json!({ "nvidia.com/gpu.product": "NVIDIA-H100-80GB-HBM3", "nvidia.com/gpu.sharing-strategy": "none" }),
                ),
                node(
                    "mps",
                    json!({ "nvidia.com/gpu": "0" }),
                    json!({ "nvidia.com/gpu.product": "Tesla-T4-SHARED", "nvidia.com/gpu.sharing-strategy": "mps" }),
                ),
            ],
            pods: vec![
                pod("ai", "slice", "mig", json!({ mig: "1" })),
                pod("ai", "part", "mps", json!({ "nvidia.com/gpu": "1" })),
            ],
            ..Default::default()
        };
        let cluster = cluster.connect().await;
        for (name, sharing, unit) in [
            ("slice", GpuSharing::Mig, GpuUnit::Partition),
            ("part", GpuSharing::Mps, GpuUnit::Share),
        ] {
            let node = cluster.pod_details("ai", name).await.node.unwrap();
            let slot = &node.slots[0];
            assert_eq!((node.sharing, slot.unit), (Some(sharing), unit), "{name}");
            assert_eq!((slot.capacity, slot.requested), (0, None), "{name}");
        }
    }

    #[tokio::test]
    async fn objects_without_gpus_have_no_gpu_details() {
        let cluster = cluster_for_details(vec![]).connect().await;
        for (kind, namespace, name) in [
            ("Node", None, "cpu-1"),
            ("Pod", Some("ai"), "web"),
            ("Pod", Some("ai"), "ended"),
        ] {
            let target = cluster.target(kind, namespace, name);
            assert!(cluster.details(&target).await.is_none(), "{name}");
        }
    }

    #[tokio::test]
    async fn the_demo_cluster_has_gpu_details() {
        let engine = WackOpsEngine::new_for_test();
        engine.enable_demo_mode().await;
        let demo = crate::demo::DemoCluster::primary();
        let objects = demo.resources.iter().filter(|r| r.gpu.is_some());
        let mut found = Vec::new();
        for object in objects {
            let target = &object.resource_ref;
            let detail = engine.get_detail(target, Generation(1)).await.data.unwrap();
            if detail.uses_gpu {
                let details = engine.get_gpu_details(target, Generation(1)).await;
                let details = details.data.unwrap();
                assert!(details.node.is_some() || details.pod.is_some());
                found.push(target.name.clone());
            }
        }
        assert_eq!(found.len(), 4, "{found:?}");

        let context = &demo.resources[0].resource_ref.context_id;
        let all = NamespaceScope::AllNamespaces;
        let overview = engine.get_gpu_overview(context, Generation(1), &all).await;
        let overview = overview.data.unwrap();
        let scaler = &workload(&overview, "transcribe").scaler;
        assert_eq!(scaler.as_ref().unwrap().facts.state, ScalerState::Idle);
    }

    impl Connected {
        async fn incidents(&self, scope: &NamespaceScope) -> Vec<IncidentFinding> {
            let report = self
                .engine
                .get_incidents(&self.context, self.generation, scope)
                .await;
            let found = report.data.unwrap().findings.into_iter();
            found
                .filter(|f| f.category == FindingCategory::Incident)
                .collect()
        }
    }

    impl Cluster {
        async fn incidents(self) -> Vec<IncidentFinding> {
            let connected = self.connect().await;
            connected.incidents(&NamespaceScope::AllNamespaces).await
        }

        /// The titles of all incidents. Home has to count the same ones.
        async fn incident_titles(self) -> Vec<String> {
            let connected = self.connect().await;
            let all = NamespaceScope::AllNamespaces;
            let found = connected.incidents(&all).await;
            let home = connected
                .engine
                .build_home_overview(&connected.context, connected.generation, &all)
                .await;
            assert_eq!(home.incident_count, Some(found.len()));
            found.into_iter().map(|f| f.title).collect()
        }
    }

    #[tokio::test]
    async fn home_counts_every_kind_of_workload_that_is_not_ready() {
        let meta = |name: &str| json!({ "name": name, "namespace": "ai", "uid": name });
        let stateful_set = |name: &str, wanted: i64, ready: i64| json!({ "metadata": meta(name), "spec": { "replicas": wanted }, "status": { "readyReplicas": ready } });
        let agent = json!({ "metadata": meta("agent"), "spec": {}, "status": {
            "desiredNumberScheduled": 2, "numberReady": 1, "numberAvailable": 1, "updatedNumberScheduled": 2
        } });
        let cluster = |denied| Cluster {
            deployments: Some(Vec::new()),
            stateful_sets: Some(vec![
                stateful_set("queue", 3, 0),
                stateful_set("store", 1, 1),
                stateful_set("asleep", 0, 0),
            ]),
            daemon_sets: Some(vec![agent.clone()]),
            denied,
            ..gpu_cluster(Vec::new())
        };
        let home = async |cluster: Cluster| {
            let c = cluster.connect().await;
            let all = NamespaceScope::AllNamespaces;
            c.engine
                .build_home_overview(&c.context, c.generation, &all)
                .await
        };

        let seen = home(cluster(Vec::new())).await;
        assert_eq!(seen.workloads_degraded, Some(0));
        assert_eq!(seen.statefulsets_degraded, Some(1));
        assert_eq!(seen.daemonsets_degraded, Some(1));
        // This API server has no CronJobs to read
        assert_eq!(seen.workloads_unread, ["CronJobs"]);

        let seen = home(cluster(vec!["/apis/apps/v1/statefulsets"])).await;
        assert_eq!(seen.statefulsets_total, None);
        assert_eq!(seen.statefulsets_degraded, None);
        assert_eq!(seen.daemonsets_degraded, Some(1));
        assert_eq!(seen.workloads_unread, ["StatefulSets", "CronJobs"]);
    }

    #[tokio::test]
    async fn the_dependency_graph_names_the_kinds_that_could_not_be_read() {
        let connected = gpu_cluster(Vec::new()).connect().await;
        let graph = connected
            .engine
            .get_dependency_graph(
                &connected.context,
                connected.generation,
                &NamespaceScope::AllNamespaces,
            )
            .await;
        assert_eq!(graph.state, RequestState::Live);
        let unread: Vec<String> = graph
            .data
            .unwrap()
            .unread
            .into_iter()
            .map(|u| u.resource)
            .collect();
        assert!(unread.contains(&"services".to_string()), "{unread:?}");
        assert!(!unread.contains(&"nodes".to_string()), "{unread:?}");
        assert!(!unread.contains(&"pods".to_string()), "{unread:?}");
    }

    fn gpus(count: &str) -> Value {
        json!({ "nvidia.com/gpu": count })
    }

    fn gpu_cluster(pods: Vec<Value>) -> Cluster {
        Cluster {
            nodes: vec![node("gpu-1", gpus("1"), rtx_labels())],
            pods,
            ..Default::default()
        }
    }

    /// A Pod without a node, as the scheduler leaves it.
    fn waiting(namespace: &str, name: &str, count: &str, reason: &str) -> Value {
        let mut pod = pod(namespace, name, "", gpus(count));
        pod["spec"].as_object_mut().unwrap().remove("nodeName");
        pod["status"] = json!({
            "phase": "Pending",
            "conditions": [{ "type": "PodScheduled", "status": "False", "reason": reason,
                "message": "0/1 nodes are available: 1 Insufficient nvidia.com/gpu." }]
        });
        pod
    }

    fn of_deployment(mut pod: Value, name: &str, version: &str) -> Value {
        pod["metadata"]["labels"]["pod-template-hash"] = json!(version);
        pod["metadata"]["ownerReferences"] = json!([{
            "apiVersion": "apps/v1", "kind": "ReplicaSet", "controller": true,
            "name": format!("{name}-{version}"), "uid": format!("rs-{version}")
        }]);
        pod
    }

    /// The first container that loads model files did not end well.
    fn with_failed_files(mut pod: Value, state: Value, last: Value) -> Value {
        pod["status"]["phase"] = json!("Pending");
        pod["status"]["conditions"] = json!([{ "type": "Ready", "status": "False" }]);
        pod["status"]["containerStatuses"] = json!([]);
        pod["status"]["initContainerStatuses"] = json!([{
            "name": "stage-model-artifact", "restartCount": 4, "ready": false,
            "state": state, "lastState": last
        }]);
        pod
    }

    fn not_ready(message: &str) -> Value {
        json!({ "conditions": [{ "type": "Ready", "status": "False", "message": message }] })
    }

    #[tokio::test]
    async fn explains_why_a_pod_gets_no_gpu() {
        let blocked = |name, count| waiting("ai", name, count, "Unschedulable");
        let holder = pod("shop", "render", "gpu-1", gpus("1"));
        let found = gpu_cluster(vec![holder.clone(), blocked("chat-0", "1")])
            .incidents()
            .await;
        let [blocked_pod] = found.as_slice() else {
            panic!("{found:?}")
        };
        assert_eq!(blocked_pod.title, "No node for GPU Pod chat-0");
        assert_eq!(blocked_pod.severity, FindingSeverity::Critical);
        assert_eq!(blocked_pod.target.uid, "pod-chat-0");
        assert_eq!(
            blocked_pod.summary,
            "It needs 1 x nvidia.com/gpu. No node that accepts Pods has a free nvidia.com/gpu."
        );
        let evidence: Vec<_> = blocked_pod.evidence.iter().map(|e| &*e.message).collect();
        assert_eq!(
            evidence,
            [
                "0/1 nodes are available: 1 Insufficient nvidia.com/gpu.",
                "1 of 1 x nvidia.com/gpu in use, by shop/render",
            ]
        );

        let summary = async |cluster: Cluster| cluster.incidents().await.remove(0).summary;
        let too_big = summary(gpu_cluster(vec![blocked("big", "2")])).await;
        assert!(too_big.contains("No node has more than 1 x"), "{too_big}");
        let other = summary(gpu_cluster(vec![blocked("tainted", "1")])).await;
        assert!(other.contains("something else keeps it"), "{other}");
        let mut amd = blocked("amd", "1");
        amd["spec"]["containers"][0]["resources"] = json!({ "limits": { "amd.com/gpu": "1" } });
        let none = summary(gpu_cluster(vec![amd])).await;
        assert!(
            none.contains("No node reports a usable amd.com/gpu"),
            "{none}"
        );

        // Without the Pods of other namespaces, nobody knows who holds the GPU
        let scope = NamespaceScope::Single {
            namespace: "payments".into(),
        };
        let mine = waiting("payments", "mine", "1", "Unschedulable");
        let cluster = gpu_cluster(vec![holder.clone(), mine]).connect().await;
        let found = cluster.incidents(&scope).await;
        assert!(found[0].summary.contains("were not checked"), "{found:?}");
        assert_eq!(found[0].evidence.len(), 1);

        // Free, but on a node that takes no new Pods
        let mut cordoned = gpu_cluster(vec![blocked("chat-0", "1")]);
        cordoned.nodes[0]["spec"] = json!({ "unschedulable": true });
        let found = cordoned.incidents().await;
        assert!(
            found[0].guidance.contains("Node gpu-1 has enough free"),
            "{found:?}"
        );

        // A queue holds this one back on purpose
        let queued = waiting("ai", "queued", "1", "SchedulingGated");
        assert!(
            gpu_cluster(vec![holder, queued])
                .incidents()
                .await
                .is_empty()
        );
    }

    #[tokio::test]
    async fn sees_a_rolling_update_that_waits_for_its_own_gpu() {
        let created = |mut pod: Value, time: &str| {
            pod["metadata"]["creationTimestamp"] = json!(time);
            pod
        };
        let (early, late) = ("2026-12-26T15:00:00Z", "2026-12-27T15:00:00Z");
        let cluster = |name, count, created_at| {
            let old = of_deployment(pod("ai", "chat-old", "gpu-1", gpus("1")), "chat", "v1");
            let new = of_deployment(
                waiting("ai", "chat-new", count, "Unschedulable"),
                name,
                "v2",
            );
            gpu_cluster(vec![created(old, early), created(new, created_at)])
        };
        let found = cluster("chat", "1", late).incidents().await;
        assert_eq!(found[0].severity, FindingSeverity::Warning);
        assert!(found[0].summary.contains("older Pod chat-old"), "{found:?}");
        assert!(found[0].guidance.contains("maxSurge"));

        // To stop the old Pod would not help, or it is not an older version of the same
        let mut free_node = cluster("chat", "1", late);
        free_node.nodes.push(node("gpu-2", gpus("1"), rtx_labels()));
        let mut no_plugin = cluster("chat", "1", late);
        no_plugin.nodes[0]["status"]["allocatable"] = gpus("0");
        let mut stopping = cluster("chat", "1", late);
        stopping.pods[0]["metadata"]["deletionTimestamp"] = json!(late);
        let mut cordoned = cluster("chat", "1", late);
        cordoned.nodes[0]["spec"] = json!({ "unschedulable": true });
        for other in [
            free_node,
            no_plugin,
            stopping,
            cordoned,
            cluster("chat", "2", late),
            cluster("search", "1", late),
            cluster("chat", "1", "2026-12-25T15:00:00Z"),
        ] {
            let found = other.incidents().await;
            let found = found.iter().find(|f| f.target.name == "chat-new").unwrap();
            assert_eq!(found.severity, FindingSeverity::Critical, "{found:?}");
            assert!(!found.guidance.contains("maxSurge"), "{found:?}");
        }
    }

    #[tokio::test]
    async fn a_preview_warns_if_a_restart_will_wait_for_a_gpu() {
        let deployment = |container: Value| {
            json!({
                "apiVersion": "apps/v1", "kind": "Deployment",
                "metadata": { "name": "chat", "namespace": "ai", "uid": "chat" },
                "spec": { "replicas": 1, "template": { "spec": { "containers": [container] } } }
            })
        };
        let warnings = async |kind: MutationKind, yaml: Option<Value>, denied| {
            let metadata = |name: &str| json!({ "name": name, "namespace": "ai", "uid": name });
            let mut set = metadata("rs-v1");
            set["ownerReferences"] = json!([{
                "apiVersion": "apps/v1", "kind": "Deployment", "controller": true, "name": "chat", "uid": "chat"
            }]);
            let mut pods = vec![of_deployment(
                pod("ai", "chat-old", "gpu-1", gpus("1")),
                "chat",
                "v1",
            )];
            let mut cluster = gpu_cluster(Vec::new());
            // Another namespace holds the GPU of the second node
            cluster.nodes.push(node("gpu-2", gpus("1"), rtx_labels()));
            pods.push(pod("payments", "fraud", "gpu-2", gpus("1")));
            let Connected {
                engine, context, ..
            } = Cluster {
                pods,
                deployments: Some(vec![deployment(
                    json!({ "name": "main", "image": "app:1" }),
                )]),
                replica_sets: Some(vec![json!({ "metadata": set, "spec": { "replicas": 1 } })]),
                denied,
                ..cluster
            }
            .connect()
            .await;
            let target = ResourceRef {
                context_id: context.clone(),
                api_version: "apps/v1".into(),
                kind: "Deployment".into(),
                plural: "deployments".into(),
                namespace: Some("ai".into()),
                name: "chat".into(),
                uid: "chat".into(),
                resource_version: None,
            };
            let request = MutationRequest {
                context_id: context,
                target: target.clone(),
                mutation_kind: kind,
                desired_replicas: Some(2),
                yaml_content: yaml.map(|y| y.to_string()),
                config_map_data: None,
                target_revision: None,
                preview_id: None,
                ai_attribution: None,
            };
            let preview = engine.preview_action(request).await.unwrap();
            let radius = engine.get_blast_radius(&preview.preview_id).await.unwrap();
            let warnings = radius.unwrap().warnings;
            if kind == MutationKind::Restart {
                let simulated = engine.simulate_change(&target, SimulatedChange::Restart);
                assert_eq!(simulated.await.unwrap().unwrap().warnings, warnings);
            }
            warnings.join(" ")
        };
        let waits = warnings(MutationKind::Restart, None, vec![]).await;
        assert!(waits.starts_with("The update will wait"), "{waits}");
        let more = warnings(MutationKind::Scale, None, vec![]).await;
        assert!(more.starts_with("The new Pod has to wait"), "{more}");
        for path in ["/api/v1/nodes", "/api/v1/pods"] {
            let unknown = warnings(MutationKind::Restart, None, vec![path]).await;
            assert!(unknown.contains("It is unknown if"), "{path}: {unknown}");
        }
        let edited = async |container| {
            warnings(MutationKind::ApplyYaml, Some(deployment(container)), vec![]).await
        };
        let image = edited(json!({ "name": "main", "image": "app:2" })).await;
        assert!(image.starts_with("The update will wait"), "{image}");
        // The new Pods can ask for fewer GPUs
        let resources = json!({ "limits": { "cpu": "1" } });
        let fewer = edited(json!({ "name": "main", "image": "app:2", "resources": resources }));
        assert_eq!(fewer.await, "");
    }

    #[tokio::test]
    async fn a_simulation_reads_the_object_first() {
        let deployment = |name: &str, replicas: i64| {
            json!({
                "metadata": { "name": name, "namespace": "ai", "uid": name },
                "spec": { "replicas": replicas }
            })
        };
        let cluster = |denied| Cluster {
            deployments: Some(vec![deployment("chat", 1), deployment("asleep", 0)]),
            denied,
            ..gpu_cluster(vec![of_deployment(
                pod("ai", "chat-old", "gpu-1", gpus("1")),
                "chat",
                "v1",
            )])
        };
        let simulate = async |denied, name: &str, change| {
            let connected = cluster(denied).connect().await;
            let mut target = connected.target("Deployment", Some("ai"), name);
            (target.api_version, target.uid) = ("apps/v1".into(), name.into());
            connected.engine.simulate_change(&target, change).await
        };
        for change in [
            SimulatedChange::Delete,
            SimulatedChange::Restart,
            SimulatedChange::ScaleToZero,
        ] {
            let gone = simulate(vec![], "gone", change).await.unwrap_err();
            assert!(gone.message.contains("no longer exists"), "{gone:?}");
            // Without the right to read it, the lists still tell something
            let path = "/apis/apps/v1/namespaces/ai/deployments/chat";
            let found = simulate(vec![path], "chat", change).await.unwrap();
            assert!(found.is_some(), "{change:?}");
            let asleep = simulate(vec![], "asleep", change).await.unwrap();
            assert_eq!(asleep.is_none(), change == SimulatedChange::ScaleToZero);
        }
    }

    #[tokio::test]
    async fn finds_nodes_that_offer_too_few_gpus() {
        let plugin = |name| daemon_pod("plugin-x", "nvidia-device-plugin-daemonset", name);
        let with = |capacity: Value, allocatable: &str, pods| {
            let mut node = node("gpu-1", capacity, rtx_labels());
            node["status"]["allocatable"] = gpus(allocatable);
            Cluster {
                nodes: vec![node],
                pods,
                ..Default::default()
            }
        };
        let none = ["Node gpu-1 offers no GPUs"];
        // The plugin runs but found no GPU, or it is gone
        let titles = with(json!({}), "0", vec![plugin("gpu-1")]).incident_titles();
        assert_eq!(titles.await, none);
        let found = with(gpus("0"), "0", vec![pod("a", "b", "gpu-1", json!({}))]);
        let found = found.incidents().await;
        assert_eq!(found[0].title, none[0]);
        assert_eq!(found[0].evidence[1].message, "None found on this node.");
        let found = with(gpus("4"), "3", vec![plugin("gpu-1")])
            .incidents()
            .await;
        assert_eq!(found[0].title, "Node gpu-1 has GPUs that cannot be used");
        assert_eq!(found[0].summary, "Only 3 of 4 x nvidia.com/gpu usable.");

        // GPUs may be handed out in another way, the node is new, or it is not ready at all
        let quiet = async |cluster: Cluster| {
            let titles = cluster.incident_titles().await;
            assert!(!titles.iter().any(|t| t.contains("GPU")), "{titles:?}");
        };
        quiet(with(json!({}), "0", vec![])).await;
        let mut new = with(json!({}), "0", vec![plugin("gpu-1")]);
        new.nodes[0]["metadata"]["creationTimestamp"] = json!(chrono::Utc::now().to_rfc3339());
        quiet(new).await;
        let mut lost = with(gpus("0"), "0", vec![plugin("gpu-1")]);
        lost.nodes[0]["status"]["conditions"][0]["status"] = json!("False");
        quiet(lost).await;
        quiet(with(gpus("1"), "1", vec![plugin("gpu-1")])).await;
    }

    #[tokio::test]
    async fn finds_gpu_software_that_fails() {
        let failing = |name: &str, daemon_set| {
            let mut pod = daemon_pod(name, daemon_set, "gpu-1");
            pod["status"]["conditions"][0]["status"] = json!("False");
            pod["status"]["containerStatuses"][0]["ready"] = json!(false);
            pod
        };
        let titles = gpu_cluster(vec![
            failing("plugin-x", "nvidia-device-plugin-daemonset"),
            failing("exporter-x", "nvidia-dcgm-exporter"),
        ])
        .incident_titles();
        assert_eq!(titles.await, ["Device plugin on Node gpu-1 is not healthy"]);

        // The state of the Pod counts, and not that of its first container
        let state = async |init: Value| {
            let mut driver = failing("driver-x", "nvidia-driver-daemonset");
            driver["spec"]["initContainers"] = json!([{ "name": "a-first" }]);
            driver["status"]["initContainerStatuses"] =
                json!([{ "name": "a-first", "ready": false, "restartCount": 3, "state": init }]);
            let found = gpu_cluster(vec![driver]).incidents().await;
            let driver = found
                .iter()
                .find(|f| f.title.starts_with("Driver"))
                .unwrap();
            driver.evidence[0].message.clone()
        };
        let done = json!({ "terminated": { "exitCode": 0, "reason": "Completed" } });
        assert_eq!(state(done).await, "Not ready");
        let crashing = json!({ "waiting": { "reason": "CrashLoopBackOff" } });
        assert!(state(crashing).await.contains("CrashLoopBackOff"));

        let mut starting = failing("plugin-x", "nvidia-device-plugin-daemonset");
        starting["metadata"]["creationTimestamp"] = json!(chrono::Utc::now().to_rfc3339());
        assert!(gpu_cluster(vec![starting]).incidents().await.is_empty());
    }

    #[tokio::test]
    async fn finds_model_files_that_do_not_arrive() {
        let service = |status| Some(vec![service("chat", status)]);
        let ended = |code: i64, reason: &str| json!({ "terminated": { "exitCode": code, "reason": reason } });
        let crashing = json!({ "waiting": { "reason": "CrashLoopBackOff" } });
        let again = json!({ "running": { "startedAt": chrono::Utc::now().to_rfc3339() } });
        let pulling = json!({ "waiting": { "reason": "ImagePullBackOff" } });
        for (state, last, problem, hint) in [
            (
                crashing,
                ended(1, "Error"),
                "failed with exit code 1,",
                "logs",
            ),
            (
                again,
                ended(137, "OOMKilled"),
                "failed with exit code 137 and runs again,",
                "memory limit",
            ),
            (
                pulling,
                json!({}),
                "cannot start (ImagePullBackOff),",
                "image",
            ),
        ] {
            let pod = with_failed_files(predictor("chat", "gpu-1"), state, last);
            let mut cluster = gpu_cluster(vec![pod]);
            cluster.services = service(not_ready("Deployment does not have minimum availability."));
            let found = cluster.incidents().await;
            // The service and the container have no findings of their own for the same problem
            let [found] = found.as_slice() else {
                panic!("{found:?}")
            };
            assert_eq!(found.title, "Model files are missing: Pod chat-predictor-0");
            assert!(found.summary.contains(problem), "{}", found.summary);
            assert!(
                found
                    .summary
                    .ends_with("It belongs to InferenceService chat.")
            );
            assert!(found.guidance.contains(hint), "{}", found.guidance);
        }
        // Not an AI workload, only a similar name
        let mut database = with_failed_files(
            pod("shop", "db", "gpu-1", json!({})),
            ended(1, "Error"),
            json!({}),
        );
        database["spec"]["initContainers"] = json!([{ "name": "stage-model-artifact" }]);
        let titles = gpu_cluster(vec![database]).incident_titles().await;
        assert!(
            !titles.iter().any(|t| t.contains("Model files")),
            "{titles:?}"
        );
    }

    #[tokio::test]
    async fn finds_ai_services_that_are_not_available() {
        let with = |service: Value, pods| {
            let mut cluster = gpu_cluster(pods);
            cluster.services = Some(vec![service]);
            cluster
        };
        let broken = || service("chat", not_ready("Ingress is not ready."));
        let found = with(broken(), vec![predictor("chat", "gpu-1")]);
        let found = found.incidents().await;
        assert_eq!(found[0].title, "InferenceService chat is not ready");
        assert_eq!(found[0].severity, FindingSeverity::Warning);
        assert_eq!(found[0].evidence[0].message, "Ingress is not ready.");

        // Also if it could scale to zero, because it reports ready while it is idle
        let mut elastic = broken();
        elastic["spec"] = json!({ "predictor": { "minReplicas": 0 } });
        let found = with(elastic, vec![]).incidents().await;
        assert_eq!(found[0].summary, "WackOps found no active Pods of it.");
        assert_eq!(found[0].severity, FindingSeverity::Critical);

        let mut failed = not_ready("Predictor is not ready.");
        failed["modelStatus"] = json!({
            "transitionStatus": "BlockedByFailedLoad",
            "lastFailureInfo": { "reason": "ModelLoadFailed", "exitCode": 1 }
        });
        let found = with(service("chat", failed), vec![]).incidents().await;
        assert!(
            found[0].summary.contains("ModelLoadFailed (exit code 1)"),
            "{found:?}"
        );

        let mut cluster = gpu_cluster(vec![]);
        let mut nim = service("nim", not_ready("The image pull secret is missing."));
        nim["status"]["state"] = json!("NotReady");
        cluster.nim_services = Some(vec![nim]);
        let found = cluster.incidents().await;
        assert_eq!(
            found[0].evidence[0].message,
            "The image pull secret is missing."
        );

        // Just created, or stopped on purpose
        let mut new = broken();
        new["metadata"]["creationTimestamp"] = json!(chrono::Utc::now().to_rfc3339());
        assert!(with(new, vec![]).incidents().await.is_empty());
        let mut stopped = broken();
        let stopped_condition = json!({ "type": "Stopped", "status": "True" });
        let conditions = stopped["status"]["conditions"].as_array_mut().unwrap();
        conditions.push(stopped_condition);
        assert!(with(stopped, vec![]).incidents().await.is_empty());
    }

    #[tokio::test]
    async fn gives_ai_services_time_to_start() {
        let minutes_ago = |minutes| {
            let time = chrono::Utc::now() - chrono::Duration::minutes(minutes);
            json!(time.to_rfc3339())
        };
        // A server that WackOps does not know, without a container for the model files
        let unready = |minutes, state: Value| {
            let mut pod = predictor("chat", "gpu-1");
            pod["metadata"]["creationTimestamp"] = minutes_ago(minutes);
            pod["metadata"]["name"] = json!("chat-new");
            pod["metadata"]["uid"] = json!("uid-chat-new");
            pod["spec"]["containers"][0]["image"] = json!("nvcr.io/nim/meta/llama:1.0");
            pod["spec"]["initContainers"] = json!([]);
            pod["status"]["initContainerStatuses"] = json!([]);
            pod["status"]["conditions"] = json!([{ "type": "Ready", "status": "False" }]);
            pod["status"]["containerStatuses"][0]["ready"] = json!(false);
            pod["status"]["containerStatuses"][0]["state"] = state;
            pod
        };
        let running = || json!({ "running": { "startedAt": minutes_ago(4) } });
        let creating = json!({ "waiting": { "reason": "ContainerCreating" } });
        let crashing = json!({ "waiting": { "reason": "CrashLoopBackOff" } });
        let titles = async |ready: &str, pods| {
            let mut status = not_ready("Predictor is not ready.");
            status["conditions"][0]["status"] = json!(ready);
            let mut cluster = gpu_cluster(pods);
            cluster.services = Some(vec![service("chat", status)]);
            let found = cluster.incidents().await.into_iter().map(|f| f.title);
            found.filter(|t| t.starts_with("InferenceService")).count()
        };
        let mut queued = waiting("ai", "chat-queued", "1", "SchedulingGated");
        queued["metadata"]["labels"] = json!({ "serving.kserve.io/inferenceservice": "chat" });
        assert_eq!(titles("False", vec![unready(5, running())]).await, 0);
        assert_eq!(titles("False", vec![unready(9, creating)]).await, 0);
        assert_eq!(titles("False", vec![queued]).await, 0);
        // More Pods, or a new version, start while the old one still answers
        for ready in ["False", "Unknown"] {
            let old = predictor("chat", "gpu-1");
            let pods = vec![old, unready(5, running())];
            assert_eq!(titles(ready, pods).await, 0, "{ready}");
        }
        let unseen = |minutes| {
            let mut pod = unready(minutes, json!({}));
            pod["spec"].as_object_mut().unwrap().remove("nodeName");
            pod["status"] = json!({ "phase": "Pending" });
            pod
        };
        assert_eq!(titles("False", vec![unseen(1)]).await, 0);

        assert_eq!(titles("False", vec![unseen(600)]).await, 1);
        let old = predictor("chat", "gpu-1");
        let pods = vec![old, unready(90, running())];
        assert_eq!(titles("False", pods).await, 1);
        assert_eq!(titles("False", vec![unready(90, running())]).await, 1);
        assert_eq!(titles("False", vec![unready(5, crashing.clone())]).await, 1);
        assert_eq!(titles("Unknown", vec![unready(5, crashing)]).await, 1);
    }

    #[tokio::test]
    async fn names_ai_services_that_incidents_could_not_read() {
        let mut cluster = gpu_cluster(vec![]);
        cluster.services = Some(vec![]);
        cluster.denied = vec!["/apis/serving.kserve.io/v1beta1/inferenceservices"];
        let cluster = cluster.connect().await;
        let report = cluster
            .engine
            .get_incidents(
                &cluster.context,
                cluster.generation,
                &NamespaceScope::AllNamespaces,
            )
            .await;
        let unread = report.data.unwrap().unread;
        assert!(unread.iter().any(|u| u.resource == "InferenceService"));

        let mut contexts = cluster.engine.contexts.write().await;
        let context = contexts.get_mut(&cluster.context).unwrap();
        context.descriptors_discovered = false;
        drop(contexts);
        let scope = NamespaceScope::AllNamespaces;
        let home = cluster
            .engine
            .build_home_overview(&cluster.context, cluster.generation, &scope)
            .await;
        assert!(home.incidents_unread.contains(&"AI services".to_string()));
    }

    #[tokio::test]
    async fn a_denied_list_of_ai_services_changes_nothing_else() {
        let mut cluster = gpu_cluster(vec![]);
        cluster.services = Some(vec![]);
        cluster.denied = vec!["/apis/serving.kserve.io/v1beta1/inferenceservices"];
        let cluster = cluster.connect().await;
        let (engine, all) = (&cluster.engine, NamespaceScope::AllNamespaces);
        let state = async || {
            let contexts = engine.list_contexts().await;
            let found = contexts.iter().find(|c| c.id == cluster.context);
            found.unwrap().connection_state
        };
        assert_eq!(state().await, RequestState::Live);
        let (services, unread) = engine.known_ai_services(&cluster.context, &all).await;
        assert!(services.is_empty() && unread.len() == 1);
        assert_eq!(state().await, RequestState::Live);
    }

    #[tokio::test]
    async fn critical_incidents_come_first() {
        let daemon = |name: &str, daemon_set| {
            let mut pod = daemon_pod(name, daemon_set, "gpu-1");
            pod["status"]["conditions"][0]["status"] = json!("False");
            pod["status"]["containerStatuses"][0]["ready"] = json!(false);
            pod
        };
        let mut lost = node("cpu-1", json!({}), json!({}));
        lost["status"]["conditions"][0]["status"] = json!("False");
        let mut cluster = gpu_cluster(vec![daemon("driver-x", "nvidia-driver-daemonset")]);
        cluster.nodes.push(lost);
        let found = cluster.incidents().await;
        let order: Vec<_> = found.iter().map(|f| f.severity).collect();
        assert_eq!(order, [FindingSeverity::Critical, FindingSeverity::Warning]);
    }

    #[tokio::test]
    async fn home_sums_up_gpus_and_ai_services() {
        let all = NamespaceScope::AllNamespaces;
        let payments = NamespaceScope::Single {
            namespace: "payments".into(),
        };
        let summary = async |cluster: Cluster, scope: &NamespaceScope| {
            let c = cluster.connect().await;
            let home = c
                .engine
                .build_home_overview(&c.context, c.generation, scope);
            home.await.gpus
        };
        let busy = || {
            let chat = predictor("chat", "gpu-1");
            let other = waiting("payments", "render", "2", "Unschedulable");
            let mut cluster = gpu_cluster(vec![
                chat,
                waiting("ai", "big", "4", "Unschedulable"),
                other,
            ]);
            cluster.services = Some(vec![service("broken", not_ready("No route."))]);
            cluster
        };
        let found = summary(busy(), &all).await.unwrap();
        assert_eq!(found.totals.unwrap().requested, Some(1));
        assert_eq!(found.waiting, Some(WaitingGpuPods { pods: 2, gpus: 6 }));
        let one_broken = Some(AiServiceCount { total: 1, ready: 0 });
        assert_eq!(found.services, one_broken);

        // The GPUs can be held from other namespaces
        let found = summary(busy(), &payments).await.unwrap();
        assert_eq!(found.totals.unwrap().requested, None);
        assert_eq!(found.waiting, Some(WaitingGpuPods { pods: 1, gpus: 2 }));

        let mut denied = busy();
        denied.denied = vec![
            "/api/v1/nodes",
            "/apis/serving.kserve.io/v1beta1/inferenceservices",
        ];
        let found = summary(denied, &all).await.unwrap();
        assert_eq!((found.totals, found.services), (None, None));

        // Only the Pods show that there are GPUs
        let mut no_nodes = gpu_cluster(vec![pod("ai", "chat", "gpu-1", gpus("1"))]);
        no_nodes.denied = vec!["/api/v1/nodes"];
        let found = summary(no_nodes, &all).await.unwrap();
        assert_eq!(found.totals, None);
        assert_eq!(found.waiting, Some(WaitingGpuPods { pods: 0, gpus: 0 }));

        let cpu_only = Cluster {
            nodes: vec![node("cpu-1", json!({ "cpu": "4" }), json!({}))],
            pods: vec![pod("shop", "web-0", "cpu-1", json!({}))],
            ..Default::default()
        };
        assert_eq!(summary(cpu_only, &all).await, None);

        // Its node is gone, so there is nothing left to show
        let mut left_over = gpu_cluster(vec![pod("ai", "chat", "gone", gpus("1"))]);
        left_over.nodes = vec![node("cpu-1", json!({ "cpu": "4" }), json!({}))];
        assert_eq!(summary(left_over, &all).await, None);
    }

    fn nvidia_gpu(index: usize) -> Value {
        json!({
            "name": format!("gpu-{index}"),
            "attributes": {
                "type": { "string": "gpu" }, "uuid": { "string": format!("GPU-{index}") },
                "productName": { "string": "NVIDIA H100 80GB HBM3" },
                "driverVersion": { "version": "580.65.6" }, "cudaDriverVersion": { "version": "13.0.0" }
            },
            "capacity": { "memory": { "value": "80Gi" } }
        })
    }

    fn slice(name: &str, driver: &str, generation: i64, devices: Vec<Value>) -> Value {
        json!({
            "metadata": { "name": name, "uid": name },
            "spec": {
                "driver": driver, "nodeName": "dra-1", "devices": devices,
                "pool": { "name": "dra-1", "generation": generation, "resourceSliceCount": 1 }
            }
        })
    }

    fn claim(name: &str, devices: &[&str], pods: &[&str]) -> Value {
        let results = devices.iter().map(|device| json!({ "driver": "gpu.nvidia.com", "pool": "dra-1", "device": device, "request": "gpu" }));
        let pods = pods
            .iter()
            .map(|pod| json!({ "resource": "pods", "name": pod, "uid": format!("pod-{pod}") }));
        json!({
            "metadata": { "name": name, "namespace": "ai", "uid": name },
            "spec": { "devices": { "requests": [{ "name": "gpu", "exactly": { "deviceClassName": "gpu.nvidia.com", "count": 1 } }] } },
            "status": { "allocation": { "devices": { "results": results.collect::<Vec<_>>() } }, "reservedFor": pods.collect::<Vec<_>>() }
        })
    }

    fn claim_pod(name: &str, claim: &str) -> Value {
        json!({
            "metadata": { "name": name, "namespace": "ai", "uid": format!("pod-{name}") },
            "spec": {
                "nodeName": "dra-1", "resourceClaims": [{ "name": "gpu", "resourceClaimName": claim }],
                "containers": [{ "name": "main", "image": "app", "resources": { "claims": [{ "name": "gpu" }] } }]
            },
            "status": { "phase": "Running", "conditions": [{ "type": "Ready", "status": "True" }], "containerStatuses": [{ "name": "main", "ready": true, "state": { "running": {} } }] }
        })
    }

    /// A Pod that asks for `nvidia.com/gpu` as usual, and got the GPU through DRA.
    fn usual_pod(name: &str, claim: &str) -> Value {
        let mut pod = claim_pod(name, claim);
        pod["spec"]["resourceClaims"] = json!(null);
        pod["spec"]["containers"][0]["resources"] = json!({ "limits": { "nvidia.com/gpu": "1" } });
        pod["status"]["extendedResourceClaimStatus"] = json!({
            "resourceClaimName": claim,
            "requestMappings": [{ "containerName": "main", "requestName": "r", "resourceName": "nvidia.com/gpu" }]
        });
        pod
    }

    /// Four GPUs on a node that itself reports none, as with the DRA driver of NVIDIA.
    fn dra_cluster() -> Cluster {
        let node = json!({
            "metadata": { "name": "dra-1", "uid": "dra-1" },
            "status": { "capacity": { "cpu": "8" }, "allocatable": { "cpu": "8" }, "conditions": [{ "type": "Ready", "status": "True" }] }
        });
        Cluster {
            nodes: vec![node],
            pods: vec![
                claim_pod("shared-a", "both"),
                claim_pod("shared-b", "both"),
                usual_pod("usual", "usual-claim"),
            ],
            slices: Some(vec![
                slice("old", "gpu.nvidia.com", 1, (0..8).map(nvidia_gpu).collect()),
                slice("new", "gpu.nvidia.com", 2, (0..4).map(nvidia_gpu).collect()),
                slice(
                    "domains",
                    "compute-domain.nvidia.com",
                    1,
                    vec![json!({ "name": "channel-0" })],
                ),
            ]),
            claims: Some(vec![
                claim("both", &["gpu-0"], &["shared-a", "shared-b"]),
                claim("usual-claim", &["gpu-1"], &["usual"]),
            ]),
            classes: Some(vec![json!({
                "metadata": { "name": "gpu.nvidia.com", "uid": "class" },
                "spec": {
                    "extendedResourceName": "nvidia.com/gpu",
                    "selectors": [{ "cel": { "expression": "device.driver == 'gpu.nvidia.com' && device.attributes['gpu.nvidia.com'].type == 'gpu'" } }]
                }
            })]),
            taints: Some(Vec::new()),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn gpus_from_dra_count_like_the_ones_of_a_device_plugin() {
        let cluster = dra_cluster().connect().await;
        let overview = cluster.overview(&NamespaceScope::AllNamespaces).await;
        assert!(overview.unread.is_empty());
        let [node] = &overview.nodes[..] else {
            panic!("one node has GPUs")
        };
        assert!(node.slots[0].is_device);
        assert_eq!(node.model.as_deref(), Some("NVIDIA H100 80GB HBM3"));
        assert_eq!(
            (node.gpu_count, node.memory_mib),
            (Some(4), Some(80 * 1024))
        );
        let [slots] = &node.slots[..] else {
            panic!("one kind of GPU")
        };
        // Three Pods hold two GPUs, because two of them share a claim
        assert_eq!(slots.resource, "nvidia.com/gpu");
        assert_eq!((slots.capacity, slots.requested), (4, Some(2)));
        let held: Vec<_> = node
            .pods
            .iter()
            .map(|p| {
                (
                    p.target.name.as_str(),
                    p.gpus,
                    p.devices[0].name.as_str(),
                    p.devices[0].other_pods,
                )
            })
            .collect();
        assert_eq!(
            held,
            [
                ("shared-a", 1, "gpu-0", 1),
                ("shared-b", 1, "gpu-0", 1),
                ("usual", 1, "gpu-1", 0)
            ]
        );
        let totals = overview.totals.unwrap();
        assert_eq!((totals.requested, totals.largest_free), (Some(2), Some(2)));
    }

    #[tokio::test]
    async fn without_claims_the_free_gpus_are_unknown() {
        let mut cluster = dra_cluster();
        cluster.denied = vec!["/apis/resource.k8s.io/v1/resourceclaims"];
        let cluster = cluster.connect().await;
        let overview = cluster.overview(&NamespaceScope::AllNamespaces).await;
        assert_eq!(overview.unread[0].resource, "ResourceClaims");
        assert_eq!(overview.nodes[0].slots[0].requested, None);
        let totals = overview.totals.unwrap();
        assert_eq!(
            (totals.allocatable, totals.requested, totals.largest_free),
            (4, None, None)
        );
    }

    #[tokio::test]
    async fn a_cluster_without_gpus_in_dra_reads_no_claims() {
        let mut cluster = dra_cluster();
        cluster.pods = Vec::new();
        cluster.slices = Some(Vec::new());
        let cluster = cluster.connect().await;
        cluster.overview(&NamespaceScope::AllNamespaces).await;
        let requests = cluster.requests.lock().unwrap();
        assert!(requests.iter().any(|r| r.ends_with("/resourceslices")));
        assert!(!requests.iter().any(|r| r.ends_with("/resourceclaims")));
    }

    /// The same cluster with a Deployment, whose Pod holds a GPU through a claim of its own.
    /// `taken` of the 4 GPUs are in use.
    fn with_deployment(taken: usize, asks_by_claim: bool) -> Cluster {
        let mut cluster = dra_cluster();
        let container = match asks_by_claim {
            true => {
                json!({ "name": "main", "image": "app", "resources": { "claims": [{ "name": "gpu" }] } })
            }
            false => {
                json!({ "name": "main", "image": "app", "resources": { "limits": { "nvidia.com/gpu": "1" } } })
            }
        };
        cluster.deployments = Some(vec![json!({
            "metadata": { "name": "api", "namespace": "ai", "uid": "api" },
            "spec": {
                "replicas": 1,
                "strategy": { "type": "RollingUpdate", "rollingUpdate": { "maxSurge": 1, "maxUnavailable": 0 } },
                "template": { "spec": { "containers": [container] } }
            }
        })]);
        cluster.replica_sets = Some(vec![json!({
            "metadata": { "name": "api-1", "namespace": "ai", "uid": "api-1", "ownerReferences": [{ "apiVersion": "apps/v1", "kind": "Deployment", "controller": true, "name": "api", "uid": "api" }] },
            "spec": { "replicas": 1 }
        })]);
        if asks_by_claim {
            let mut pod = claim_pod("usual", "");
            pod["spec"]["resourceClaims"] =
                json!([{ "name": "gpu", "resourceClaimTemplateName": "gpus" }]);
            pod["status"]["resourceClaimStatuses"] =
                json!([{ "name": "gpu", "resourceClaimName": "usual-claim" }]);
            cluster.pods[2] = pod;
        }
        cluster.pods[2]["metadata"]["ownerReferences"] = json!([{ "apiVersion": "apps/v1", "kind": "ReplicaSet", "controller": true, "name": "api-1", "uid": "api-1" }]);
        for index in 2..taken {
            let (pod, device) = (format!("other-{index}"), format!("gpu-{index}"));
            cluster.pods.push(claim_pod(&pod, &pod));
            let claims = cluster.claims.as_mut().unwrap();
            claims.push(claim(&pod, &[&device], &[&pod]));
        }
        cluster
    }

    async fn warnings_of_restart(cluster: Cluster) -> String {
        let cluster = cluster.connect().await;
        let all = NamespaceScope::AllNamespaces;
        let (engine, context) = (&cluster.engine, &cluster.context);
        let list = engine
            .list_resources(
                context,
                cluster.generation,
                "deployments",
                Some("apps/v1"),
                &all,
            )
            .await;
        let target = &list.data.unwrap()[0].resource_ref;
        let radius = engine.simulate_change(target, SimulatedChange::Restart);
        radius.await.unwrap().unwrap().warnings.join(" ")
    }

    #[tokio::test]
    async fn a_restart_is_checked_against_the_gpus_of_dra() {
        for asks_by_claim in [false, true] {
            let free = warnings_of_restart(with_deployment(3, asks_by_claim)).await;
            assert_eq!(free, "");
            let full = warnings_of_restart(with_deployment(4, asks_by_claim)).await;
            assert!(full.contains("has 1 x nvidia.com/gpu free"), "{full}");
        }
        // No rule can make a GPU free, so a full cluster stays full without them
        let mut cluster = with_deployment(4, false);
        cluster.denied = vec!["/apis/resource.k8s.io/v1beta2/devicetaintrules"];
        let full = warnings_of_restart(cluster).await;
        assert!(full.contains("has 1 x nvidia.com/gpu free"), "{full}");
        // What a taint rule keeps away is not free
        let mut cluster = with_deployment(3, false);
        cluster.taints = Some(vec![taint_rule("gpu-3")]);
        let tainted = warnings_of_restart(cluster).await;
        assert!(tainted.contains("has 1 x nvidia.com/gpu free"), "{tainted}");
    }

    fn taint_rule(device: &str) -> Value {
        json!({
            "metadata": { "name": "broken", "uid": "broken" },
            "spec": {
                "deviceSelector": { "driver": "gpu.nvidia.com", "pool": "dra-1", "device": device },
                "taint": { "key": "broken", "effect": "NoSchedule" }
            }
        })
    }

    const DRA_PATHS: [(&str, &str); 3] = [
        ("/apis/resource.k8s.io/v1/resourceslices", "ResourceSlices"),
        ("/apis/resource.k8s.io/v1/resourceclaims", "ResourceClaims"),
        ("/apis/resource.k8s.io/v1/deviceclasses", "DeviceClasses"),
    ];

    fn waiting_pod() -> Value {
        let mut pod = usual_pod("waiting", "");
        pod["spec"]["nodeName"] = json!(null);
        pod["status"] = json!({ "phase": "Pending", "conditions": [{ "type": "PodScheduled", "status": "False", "reason": "Unschedulable", "message": "0/1 nodes are available" }] });
        pod
    }

    #[tokio::test]
    async fn what_dra_hides_is_unknown_everywhere() {
        for (path, kind) in DRA_PATHS {
            let mut cluster = with_deployment(4, false);
            cluster.pods.push(waiting_pod());
            cluster.denied = vec![path];
            let warning = warnings_of_restart(cluster).await;
            let expected = format!("because WackOps could not read {kind}.");
            assert!(warning.ends_with(&expected), "{warning}");

            let mut cluster = dra_cluster();
            cluster.pods.push(waiting_pod());
            cluster.denied = vec![path];
            let cluster = cluster.connect().await;
            let (engine, context, generation) =
                (&cluster.engine, &cluster.context, cluster.generation);
            let all = NamespaceScope::AllNamespaces;
            let report = engine.get_incidents(context, generation, &all).await;
            let report = report.data.unwrap();
            assert_eq!(report.unread.last().unwrap().resource, kind);
            let blocked = report.findings.iter().find(|f| f.target.name == "waiting");
            let blocked = &blocked.unwrap().summary;
            let expected = format!("WackOps could not read {kind}, so it is not known");
            assert!(blocked.contains(&expected), "{blocked}");

            let home = engine.build_home_overview(context, generation, &all).await;
            assert!(home.incidents_unread.contains(&kind.to_string()));
            if kind == "ResourceSlices" {
                assert!(home.gpus.unwrap().totals.is_none());
                let overview = cluster.overview(&all).await;
                assert!(overview.totals.is_none());
                assert!(overview.nodes[0].devices_unknown);
                assert_eq!(overview.nodes[0].slots[0].requested, None);
            }
        }
    }

    #[tokio::test]
    async fn claims_alone_show_that_there_may_be_gpus() {
        let mut cluster = dra_cluster();
        cluster.pods.truncate(2);
        cluster.denied = DRA_PATHS.map(|(path, _)| path).to_vec();
        let cluster = cluster.connect().await;
        let all = NamespaceScope::AllNamespaces;
        let (engine, context) = (&cluster.engine, &cluster.context);
        let home = engine.build_home_overview(context, cluster.generation, &all);
        let gpus = home.await.gpus.unwrap();
        assert_eq!((gpus.totals, gpus.waiting), (None, None));
        let overview = cluster.overview(&all).await;
        assert!(overview.totals.is_none() && !overview.pods_complete);
    }

    /// A device plugin offers 2 GPUs and a Deployment holds one. Nothing of DRA can be read.
    fn ordinary() -> Cluster {
        let node = json!({
            "metadata": { "name": "plugin", "uid": "plugin" },
            "status": { "capacity": { "nvidia.com/gpu": "2" }, "allocatable": { "nvidia.com/gpu": "2" }, "conditions": [{ "type": "Ready", "status": "True" }] }
        });
        let mut cluster = with_deployment(2, false);
        cluster.nodes = vec![node];
        let pod = &mut cluster.pods[2];
        pod["spec"]["nodeName"] = json!("plugin");
        pod["status"]["extendedResourceClaimStatus"] = json!(null);
        cluster.pods.drain(..2);
        cluster.denied = DRA_PATHS.map(|(path, _)| path).to_vec();
        cluster
    }

    #[tokio::test]
    async fn other_devices_and_kinds_of_gpus_do_not_hide_the_ones_of_a_plugin() {
        let all = NamespaceScope::AllNamespaces;
        // A claim for a network card, whose class names its driver
        let network = |devices: &[&str], classes: Vec<Value>| {
            let mut cluster = ordinary();
            cluster.denied = vec![DRA_PATHS[0].0];
            let mut pod = claim_pod("web", "card");
            pod["spec"]["nodeName"] = json!("plugin");
            cluster.pods.push(pod);
            let mut card = claim("card", devices, &["web"]);
            card["spec"]["devices"]["requests"][0]["exactly"]["deviceClassName"] = json!("dra.net");
            if devices.is_empty() {
                card["status"] = json!({});
            }
            cluster.claims = Some(vec![card]);
            cluster.classes = Some(classes);
            cluster.overview()
        };
        let class = json!({
            "metadata": { "name": "dra.net", "uid": "net" },
            "spec": { "selectors": [{ "cel": { "expression": "device.driver == 'dra.net'" } }] }
        });
        let overview = network(&[], vec![class.clone()]).await;
        assert_eq!(overview.totals.unwrap().requested, Some(1));
        assert!(overview.unread.is_empty(), "{:?}", overview.unread);
        // It got a GPU after all, or nobody knows what the class is for
        for (devices, classes) in [(&["gpu-0"][..], vec![class]), (&[], Vec::new())] {
            let overview = network(devices, classes).await;
            assert!(overview.totals.is_none());
            assert_eq!(overview.unread[0].resource, "ResourceSlices");
        }

        // A Pod that waits for a partition, which no node has
        let mut other = ordinary();
        let mut pod = waiting_pod();
        pod["spec"]["containers"][0]["resources"] =
            json!({ "limits": { "nvidia.com/mig-2g.20gb": "1" } });
        other.pods.push(pod);
        let other = other.connect().await;
        let overview = other.overview(&all).await;
        assert_eq!(overview.totals.unwrap().requested, Some(1));
        let report = other
            .engine
            .get_incidents(&other.context, other.generation, &all);
        let findings = report.await.data.unwrap().findings;
        let blocked = &findings
            .iter()
            .find(|f| f.target.name == "waiting")
            .unwrap();
        let expected = "could not read ResourceSlices";
        assert!(blocked.summary.contains(expected), "{}", blocked.summary);
    }

    /// The only GPU is in use, and one Pod waits for a partition that no node has.
    fn full_with_other_waiting() -> Cluster {
        let mut cluster = ordinary();
        for field in ["capacity", "allocatable"] {
            cluster.nodes[0]["status"][field]["nvidia.com/gpu"] = json!("1");
        }
        let mut pod = waiting_pod();
        pod["spec"]["containers"][0]["resources"] =
            json!({ "limits": { "nvidia.com/mig-2g.20gb": "1" } });
        cluster.pods.push(pod);
        cluster
    }

    #[tokio::test]
    async fn a_pod_that_waits_for_another_kind_leaves_other_answers_exact() {
        let warning = warnings_of_restart(full_with_other_waiting()).await;
        assert!(warning.contains("has 1 x nvidia.com/gpu free"), "{warning}");
        let mut cluster = full_with_other_waiting();
        let mut second = waiting_pod();
        second["metadata"]["name"] = json!("second");
        second["metadata"]["uid"] = json!("pod-second");
        cluster.pods.push(second);
        let c = cluster.connect().await;
        let all = NamespaceScope::AllNamespaces;
        let report = c.engine.get_incidents(&c.context, c.generation, &all).await;
        let findings = report.data.unwrap().findings;
        let blocked = findings.iter().find(|f| f.target.name == "second").unwrap();
        let expected = "No node that accepts Pods has";
        assert!(blocked.summary.contains(expected), "{}", blocked.summary);
    }

    #[tokio::test]
    async fn a_node_that_may_have_moved_to_dra_is_unknown_without_its_slices() {
        let all = NamespaceScope::AllNamespaces;
        // The kubelet still names the resource of the plugin that is gone
        let mut moved = ordinary();
        for field in ["capacity", "allocatable"] {
            moved.nodes[0]["status"][field]["nvidia.com/gpu"] = json!("0");
        }
        moved.pods.clear();
        // Or another node moved, and the first one still has its plugin
        let c = moved.connect().await;
        assert!(c.overview(&all).await.totals.is_none());
        for gpus in [json!({ "cpu": "4" }), json!({ "nvidia.com/gpu": "0" })] {
            let mut cluster = ordinary();
            cluster.nodes.push(labelled(gpus));
            cluster.pods.push(waiting_pod());
            let c = cluster.connect().await;
            let overview = c.overview(&all).await;
            assert!(overview.totals.is_none());
            assert_eq!(overview.unread[0].resource, "ResourceSlices");
            let node = |name: &str| {
                let mut nodes = overview.nodes.iter();
                nodes.find(|n| n.target.name == name).unwrap()
            };
            assert!(node("other").devices_unknown);
            assert!(!node("plugin").devices_unknown);
            assert_eq!(node("plugin").slots[0].requested, Some(1));
            let report = c.engine.get_incidents(&c.context, c.generation, &all);
            let findings = report.await.data.unwrap().findings;
            let titles: Vec<_> = findings.iter().map(|f| f.title.as_str()).collect();
            let blames = |t: &&str| t.contains("offers no GPUs");
            assert!(!titles.iter().any(blames), "{titles:?}");
            let blocked = findings
                .iter()
                .find(|f| f.target.name == "waiting")
                .unwrap();
            let expected = "could not read ResourceSlices";
            assert!(blocked.summary.contains(expected), "{}", blocked.summary);
        }
    }

    fn labelled(gpus: Value) -> Value {
        json!({
            "metadata": { "name": "other", "uid": "other", "labels": { "nvidia.com/gpu.present": "true" } },
            "status": { "capacity": gpus, "allocatable": gpus, "conditions": [{ "type": "Ready", "status": "True" }] }
        })
    }

    #[tokio::test]
    async fn a_broken_plugin_on_one_node_hides_nothing() {
        let all = NamespaceScope::AllNamespaces;
        let mut broken = ordinary();
        broken
            .nodes
            .push(labelled(json!({ "nvidia.com/gpu": "0" })));
        let plugin = daemon_pod("plugin-x", "nvidia-device-plugin-daemonset", "other");
        broken.pods.push(plugin);
        let mut new = ordinary();
        let mut node = labelled(json!({ "cpu": "4" }));
        node["metadata"]["creationTimestamp"] = json!(chrono::Utc::now().to_rfc3339());
        new.nodes.push(node);
        for (cluster, incidents) in [(broken, 1), (new, 0)] {
            let c = cluster.connect().await;
            let overview = c.overview(&all).await;
            assert_eq!(overview.totals.unwrap().requested, Some(1));
            assert!(overview.unread.is_empty(), "{:?}", overview.unread);
            let report = c.engine.get_incidents(&c.context, c.generation, &all);
            let findings = report.await.data.unwrap().findings;
            let blames = |f: &&IncidentFinding| f.title == "Node other offers no GPUs";
            assert_eq!(findings.iter().filter(blames).count(), incidents);
        }
    }

    #[tokio::test]
    async fn a_change_that_needs_an_unknown_kind_of_gpu_says_so() {
        let mut cluster = ordinary();
        for field in ["capacity", "allocatable"] {
            cluster.nodes[0]["status"][field] = json!({ "amd.com/gpu": "2" });
        }
        let warning = warnings_of_restart(cluster).await;
        let expected = "could not read ResourceSlices.";
        assert!(warning.ends_with(expected), "{warning}");
    }

    #[tokio::test]
    async fn unread_claims_do_not_matter_if_dra_offers_no_gpus() {
        let mut cluster = ordinary();
        cluster.denied = vec![DRA_PATHS[1].0, DRA_PATHS[2].0];
        cluster.slices = Some(Vec::new());
        let mut pod = claim_pod("web", "card");
        pod["spec"]["nodeName"] = json!("plugin");
        cluster.pods.push(pod);
        let overview = cluster.overview().await;
        assert!(overview.unread.is_empty(), "{:?}", overview.unread);
        assert_eq!(overview.totals.unwrap().requested, Some(1));
    }

    #[tokio::test]
    async fn without_any_known_gpu_the_slices_matter() {
        let mut cluster = ordinary();
        for field in ["capacity", "allocatable"] {
            cluster.nodes[0]["status"][field] = json!({ "cpu": "4" });
        }
        cluster.nodes[0]["metadata"]["labels"] = json!({ "nvidia.com/gpu.present": "true" });
        cluster.pods.clear();
        let (nodes, deployments) = (cluster.nodes.clone(), cluster.deployments.clone());
        let connected = cluster.connect().await;
        let overview = connected.overview(&NamespaceScope::AllNamespaces).await;
        assert!(overview.totals.is_none());
        let target = &overview.nodes[0].target;
        let details = connected
            .engine
            .get_gpu_details(target, connected.generation);
        assert!(details.await.data.unwrap().node.unwrap().devices_unknown);

        let mut cluster = ordinary();
        (cluster.nodes, cluster.deployments) = (nodes, deployments);
        cluster.pods[0]["spec"]["nodeName"] = json!("gone");
        let warning = warnings_of_restart(cluster).await;
        assert!(
            warning.ends_with("could not read ResourceSlices."),
            "{warning}"
        );
    }

    #[tokio::test]
    async fn a_claim_with_a_name_keeps_its_gpu_for_the_next_pod() {
        let mut cluster = with_deployment(4, true);
        cluster.pods[2]["spec"]["resourceClaims"] =
            json!([{ "name": "gpu", "resourceClaimName": "usual-claim" }]);
        cluster.pods[2]["status"]["resourceClaimStatuses"] = json!(null);
        assert_eq!(warnings_of_restart(cluster).await, "");
    }

    #[tokio::test]
    async fn a_tainted_gpu_is_not_free_after_its_pod_stops() {
        let recreated = |taints: Vec<Value>| {
            let mut cluster = with_deployment(4, false);
            let strategy = json!({ "type": "Recreate" });
            cluster.deployments.as_mut().unwrap()[0]["spec"]["strategy"] = strategy;
            cluster.taints = Some(taints);
            cluster
        };
        assert_eq!(warnings_of_restart(recreated(Vec::new())).await, "");
        let warning = warnings_of_restart(recreated(vec![taint_rule("gpu-1")])).await;
        assert!(warning.contains("has 1 x nvidia.com/gpu free"), "{warning}");
    }

    #[tokio::test]
    async fn an_app_without_gpus_reads_no_nodes_for_its_preview() {
        let mut cluster = with_deployment(2, false);
        let container = json!([{ "name": "main", "image": "app" }]);
        cluster.pods[2]["spec"]["containers"] = container.clone();
        cluster.pods[2]["status"]["extendedResourceClaimStatus"] = json!(null);
        cluster.deployments.as_mut().unwrap()[0]["spec"]["template"]["spec"]["containers"] =
            container;
        let cluster = cluster.connect().await;
        let all = NamespaceScope::AllNamespaces;
        let (engine, context) = (&cluster.engine, &cluster.context);
        let kind = ("deployments", Some("apps/v1"));
        let list = engine.list_resources(context, cluster.generation, kind.0, kind.1, &all);
        let target = list.await.data.unwrap()[0].resource_ref.clone();
        cluster.requests.lock().unwrap().clear();
        let radius = engine.simulate_change(&target, SimulatedChange::Restart);
        assert!(radius.await.unwrap().unwrap().warnings.is_empty());
        let requests = cluster.requests.lock().unwrap();
        assert!(
            !requests.iter().any(|r| r.contains("/nodes")),
            "{requests:?}"
        );
    }

    #[tokio::test]
    async fn unread_taint_rules_leave_it_open_if_a_free_gpu_helps() {
        let mut cluster = dra_cluster();
        cluster.pods.push(waiting_pod());
        cluster.denied = vec!["/apis/resource.k8s.io/v1beta2/devicetaintrules"];
        let cluster = cluster.connect().await;
        let all = NamespaceScope::AllNamespaces;
        let report = cluster
            .engine
            .get_incidents(&cluster.context, cluster.generation, &all);
        let findings = report.await.data.unwrap().findings;
        let blocked = findings
            .iter()
            .find(|f| f.target.name == "waiting")
            .unwrap();
        let expected = "could not read if a DeviceTaintRule";
        assert!(blocked.summary.contains(expected), "{}", blocked.summary);
    }

    #[tokio::test]
    async fn without_signs_of_dra_nobody_hears_about_it() {
        let mut full = ordinary();
        for field in ["capacity", "allocatable"] {
            full.nodes[0]["status"][field]["nvidia.com/gpu"] = json!("1");
        }
        let warning = warnings_of_restart(full).await;
        assert!(warning.contains("has 1 x nvidia.com/gpu free"), "{warning}");
        assert_eq!(warnings_of_restart(ordinary()).await, "");
        let cluster = ordinary().connect().await;
        let all = NamespaceScope::AllNamespaces;
        let (engine, context, generation) = (&cluster.engine, &cluster.context, cluster.generation);
        let home = engine.build_home_overview(context, generation, &all).await;
        let unread = home.incidents_unread.iter();
        let of_dra = unread.filter(|u| DRA_PATHS.iter().any(|(_, kind)| kind == u));
        assert_eq!(of_dra.count(), 0);
        assert_eq!(home.gpus.unwrap().totals.unwrap().requested, Some(1));
        assert!(cluster.overview(&all).await.unread.is_empty());
    }

    #[tokio::test]
    async fn a_waiting_pod_alone_can_point_to_dra() {
        let mut cluster = dra_cluster();
        cluster.pods = vec![waiting_pod()];
        cluster.denied = vec![DRA_PATHS[0].0];
        let cluster = cluster.connect().await;
        let all = NamespaceScope::AllNamespaces;
        let (engine, context) = (&cluster.engine, &cluster.context);
        let report = engine.get_incidents(context, cluster.generation, &all).await;
        let report = report.data.unwrap();
        assert!(report.unread.iter().any(|u| u.resource == "ResourceSlices"));
        let blocked = &report.findings[0].summary;
        assert!(blocked.contains("could not read ResourceSlices"), "{blocked}");
    }

    #[tokio::test]
    async fn home_and_the_incidents_know_the_gpus_of_dra() {
        let mut cluster = dra_cluster();
        cluster.pods.push(waiting_pod());
        cluster.taints = Some(vec![taint_rule("gpu-3")]);
        let cluster = cluster.connect().await;
        let (engine, context, generation) = (&cluster.engine, &cluster.context, cluster.generation);
        let all = NamespaceScope::AllNamespaces;
        let home = engine.build_home_overview(context, generation, &all).await;
        let totals = home.gpus.unwrap().totals.unwrap();
        assert_eq!((totals.allocatable, totals.requested), (3, Some(2)));
        let report = engine.get_incidents(context, generation, &all).await;
        let findings = report.data.unwrap().findings;
        let summary = |name: &str| {
            &findings
                .iter()
                .find(|f| f.target.name == name)
                .unwrap()
                .summary
        };
        assert!(summary("waiting").contains("Enough GPUs are free"));
        assert!(summary("dra-1").contains("3 of 4 x nvidia.com/gpu"));
    }

    #[tokio::test]
    async fn before_the_first_sync_the_gpus_of_dra_are_unknown() {
        let cluster = with_deployment(3, false).connect().await;
        let (engine, context) = (&cluster.engine, &cluster.context);
        let all = NamespaceScope::AllNamespaces;
        {
            let mut contexts = engine.contexts.write().await;
            let context = contexts.get_mut(context).unwrap();
            context.descriptors.retain(|d| d.group != "resource.k8s.io");
            context.descriptors_discovered = false;
        }
        let report = engine
            .get_incidents(context, cluster.generation, &all)
            .await;
        let unread = report.data.unwrap().unread;
        assert!(unread.iter().any(|u| u.resource == "ResourceSlices"));
    }

    #[tokio::test]
    async fn the_details_name_the_device_and_the_claim() {
        let cluster = dra_cluster().connect().await;
        let all = NamespaceScope::AllNamespaces;
        let overview = cluster.overview(&all).await;
        let node = &overview.nodes[0];
        let details = |target: ResourceRef| {
            let cluster = &cluster;
            async move {
                cluster
                    .engine
                    .get_gpu_details(&target, cluster.generation)
                    .await
                    .data
                    .unwrap()
            }
        };
        let of_node = details(node.target.clone()).await;
        assert_eq!(of_node.node.unwrap().slots[0].requested, Some(2));
        let of_pod = details(node.pods[0].target.clone()).await;
        assert_eq!(of_pod.pod.unwrap().pod.devices[0].claim, "both");
        assert_eq!(of_pod.node.unwrap().slots[0].capacity, 4);
        // Rights in the namespace of the Pod are enough for its own claims
        let mut limited = dra_cluster();
        limited.denied = vec![DRA_PATHS[1].0];
        let limited = limited.connect().await;
        let pod = node.pods[0].target.clone();
        let pod = ResourceRef {
            context_id: limited.context.clone(),
            ..pod
        };
        let of_pod = limited.engine.get_gpu_details(&pod, limited.generation);
        let of_pod = of_pod.await.data.unwrap();
        assert!(of_pod.unread.is_empty(), "{:?}", of_pod.unread);
        assert_eq!(of_pod.pod.unwrap().pod.gpus, 1);
        // The Node itself does not show that it has GPUs
        let detail = cluster.engine.get_detail(&node.target, cluster.generation);
        assert!(detail.await.data.unwrap().uses_gpu);
    }
}
