use crate::{WackOpsEngine, is_current, unreadable_error};
use futures::future::join_all;
use std::time::Instant;
use wackops_domain::{
    AI_SERVICE_KINDS, ContextId, Generation, GpuOverview, NamespaceScope, RequestState,
    ResourceSummary, ScopedResponse, UnreadSource,
};
use wackops_graph::{PodsRead, build_gpu_overview};

type Listed = ScopedResponse<Vec<ResourceSummary>>;

fn unread(resource: impl Into<String>, error: Option<wackops_domain::ErrorDetail>) -> UnreadSource {
    UnreadSource {
        resource: resource.into(),
        error: error.unwrap_or_else(unreadable_error),
    }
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
        let (nodes, pods, (services, unread_services)) = tokio::join!(
            self.list_resources(
                context_id,
                generation,
                "nodes",
                Some("v1"),
                &NamespaceScope::ClusterScoped,
            ),
            // A GPU can be held from any namespace
            self.list_resources(context_id, generation, "pods", Some("v1"), &all),
            self.list_ai_services(context_id, generation, scope),
        );
        // Without access to all namespaces, the one in scope still shows its own workloads
        let scoped_pods = match scope {
            NamespaceScope::Single { .. } if pods.state == RequestState::Unauthorized => Some(
                self.list_resources(context_id, generation, "pods", Some("v1"), scope)
                    .await,
            ),
            _ => None,
        };

        let read = match (&pods.data, scoped_pods.as_ref().map(|p| &p.data)) {
            (Some(pods), _) => PodsRead::AllNamespaces(pods),
            (None, Some(Some(pods))) => PodsRead::Partial(pods),
            _ => PodsRead::Unread,
        };
        let mut overview = build_gpu_overview(nodes.data.as_deref(), read, &services, |pod| {
            scope.matches_namespace(pod.resource_ref.namespace.as_deref())
        });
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
        overview.services_complete = unread_services.is_empty();
        overview.unread.extend(unread_services);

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

    /// Reads only kinds that the cluster has, so clusters without them get no failing request.
    async fn list_ai_services(
        &self,
        context_id: &ContextId,
        generation: Generation,
        scope: &NamespaceScope,
    ) -> (Vec<ResourceSummary>, Vec<UnreadSource>) {
        let kinds = self.list_api_resources(context_id, generation).await;
        let Some(kinds) = kinds.data else {
            return (Vec::new(), vec![unread("AI services", kinds.error)]);
        };
        let installed = kinds.iter().filter(|d| {
            AI_SERVICE_KINDS
                .iter()
                .any(|known| known.group == d.group && known.kind == d.kind)
        });
        let lists = join_all(installed.map(async |d| {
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

        let mut services = Vec::new();
        let mut failed = Vec::new();
        for (kind, list) in lists {
            if !is_current(list.state) {
                failed.push(unread(kind, list.error));
            }
            services.extend(list.data.unwrap_or_default());
        }
        (services, failed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::prod_kubeconfig;
    use serde_json::{Value, json};
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use wackops_domain::{
        FindingCategory, GpuLive, GpuNode, GpuSharing, GpuTotals, GpuUnit, GpuWorkload,
        HealthStatus, StartStep, StartStepKind, StartStepState,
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
            ];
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
                ("/apis".into(), groups(custom.iter().filter(|(.., items)| items.is_some()).map(|(group, version, plural, kind, _)| json!({
                    "metadata": { "name": group }, "versions": [{ "version": version, "resources": [
                        resource(group, version, plural, kind, "Namespaced")
                    ]}]
                })).collect())),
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
                let found: Vec<Value> = pods
                    .filter(|p| {
                        let label = p["metadata"]["labels"][key].as_str();
                        label.is_some_and(|name| name.ends_with("dcgm-exporter"))
                    })
                    .cloned()
                    .collect();
                answers.insert(query.into(), list(&found));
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
                    let mut path = request.split([' ', '?']).nth(1).unwrap_or("").to_string();
                    let target = request.split(' ').nth(1).unwrap_or("");
                    for query in ["app%3Dnvidia-dcgm-exporter", "dcgm-exporter%2C"] {
                        if path == "/api/v1/pods" && target.contains(query) {
                            path = query.to_string();
                        }
                    }
                    all_requests.lock().unwrap().push(path.clone());
                    let refusal = |code: u16, reason: &str| json!({ "kind": "Status", "apiVersion": "v1", "metadata": {}, "status": "Failure", "code": code, "reason": reason, "message": reason });
                    let (status, body) = if denied.contains(&path.as_str()) {
                        ("403 Forbidden", refusal(403, "Forbidden"))
                    } else if let Some(answer) = answers.get(&path) {
                        ("200 OK", answer.clone())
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
        assert_eq!(home.gpus, Some(totals));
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
                .get_gpu_live(&self.context, self.generation)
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
}
