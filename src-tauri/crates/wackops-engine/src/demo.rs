use crate::demo_workloads::PodTemplate;
use chrono::{DateTime, Duration, Utc};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use wackops_domain::{
    ApiResourceDescriptor, AuthMode, ConditionSummary, ConfigRefTarget, ContainerSummary,
    ContainerTermination, ContextId, ContextInfo, EventSummary, GpuFacts, GpuNodeReadings,
    GpuReading, HealthStatus, HelmListResult, HelmReleaseSummary, MaskedSecretKey, NamespaceScope,
    OwnerRefSummary, RbacVerdict, RequestState, ResourceDetail, ResourceRef, ResourceSummary, Use,
    UseKind,
};
use wackops_graph::uses_gpu;
use wackops_kube::client::standard_descriptors;
use wackops_kube::projection::project_dynamic_object;

pub const DEMO_CTX_PRIMARY: &str = "demo-sandbox-primary";
pub const DEMO_CTX_RESTRICTED: &str = "demo-sandbox-restricted";

#[derive(Debug, Clone)]
pub struct DemoCluster {
    pub context: ContextInfo,
    pub namespaces: Vec<String>,
    pub descriptors: Vec<ApiResourceDescriptor>,
    pub resources: Vec<ResourceSummary>,
    pub events: Vec<EventSummary>,
    pub helm_releases: Vec<HelmReleaseSummary>,
    pub config_maps: BTreeMap<(String, String), BTreeMap<String, String>>,
    pub secrets: BTreeMap<(String, String), BTreeMap<String, String>>,
    pub rbac_restricted: bool,
    pub simulated_offline: bool,
    /// By the uid of the workload.
    pub pod_templates: BTreeMap<String, PodTemplate>,
    pub pods_started: u32,
}

pub fn is_suspended(cron_job: &ResourceSummary) -> bool {
    let suspended = cron_job.summary_fields.get("Suspended");
    suspended.is_some_and(|value| value == "Yes")
}

impl DemoCluster {
    /// Readings that fit the GPU Pods of the demo cluster.
    pub fn gpu_readings(&self) -> Vec<GpuNodeReadings> {
        let node = "k8s-gpu-01";
        if !self.resources.iter().any(|r| r.resource_ref.name == node) {
            return Vec::new();
        }
        let exporter = "nvidia-dcgm-exporter-7c2lx";
        if !self
            .resources
            .iter()
            .any(|r| r.resource_ref.name == exporter)
        {
            return Vec::new();
        }
        // Memory in MiB, load in %, temperature and power. The first ones keep their GPUs.
        let known = [
            ("chat-70b", 0, (74_310, 91, 64, 352)),
            ("chat-70b", 1, (74_296, 88, 62, 347)),
            ("embeddings", 2, (21_774, 0, 41, 88)),
        ];
        let mut gpus = [((4, 0, 33, 57), None); 4];
        let mut others = Vec::new();
        for pod in &self.resources {
            let Some(GpuFacts::Pod(facts)) = &pod.gpu else {
                continue;
            };
            if pod.node_name.as_deref() != Some(node) {
                continue;
            }
            let mine = known
                .iter()
                .filter(|(start, ..)| pod.resource_ref.name.starts_with(start));
            for (_, index, reading) in mine.clone() {
                gpus[*index] = (*reading, Some(pod));
            }
            if mine.count() == 0 {
                let count = facts.requests.get("nvidia.com/gpu").copied().unwrap_or(0);
                others.extend((0..count).map(|_| pod));
            }
        }
        let free = gpus.iter_mut().filter(|gpu| gpu.1.is_none());
        for (gpu, pod) in free.zip(others) {
            *gpu = ((18_420, 37, 48, 140), Some(pod));
        }
        let gpus = gpus.into_iter().enumerate();
        vec![GpuNodeReadings {
            node: node.into(),
            exporter: format!("monitoring/{exporter}"),
            gpus: gpus
                .map(|(i, ((used, load, temperature, power), pod))| GpuReading {
                    id: format!("demo-gpu-{i}"),
                    name: format!("GPU {i}"),
                    memory_used_mib: Some(used),
                    memory_total_mib: Some(81_920),
                    load_percent: Some(load),
                    temperature_celsius: Some(temperature),
                    power_watts: Some(power),
                    pods: pod
                        .map(|pod| format!("ai-serving/{}", pod.resource_ref.name))
                        .into_iter()
                        .collect(),
                    ..Default::default()
                })
                .collect(),
            error: None,
        }]
    }

    pub fn primary() -> Self {
        let ctx_id = ContextId::new(DEMO_CTX_PRIMARY);
        let now = Utc::now();
        let mut descriptors = standard_descriptors();
        descriptors.push(ApiResourceDescriptor {
            group: "argoproj.io".into(),
            version: "v1alpha1".into(),
            api_version: "argoproj.io/v1alpha1".into(),
            kind: "Application".into(),
            plural: "applications".into(),
            namespaced: true,
            verbs: vec!["get".into(), "list".into(), "watch".into(), "patch".into()],
            is_crd: true,
            category: "Custom Resources".into(),
            printer_columns: Vec::new(),
        });

        descriptors.push(ApiResourceDescriptor {
            group: "serving.kserve.io".into(),
            version: "v1beta1".into(),
            api_version: "serving.kserve.io/v1beta1".into(),
            kind: "InferenceService".into(),
            plural: "inferenceservices".into(),
            namespaced: true,
            verbs: vec!["get".into(), "list".into(), "watch".into(), "patch".into()],
            is_crd: true,
            category: "Custom Resources".into(),
            printer_columns: Vec::new(),
        });

        for (kind, plural, namespaced) in [
            ("ClusterQueue", "clusterqueues", false),
            ("LocalQueue", "localqueues", true),
            ("Workload", "workloads", true),
        ] {
            descriptors.push(ApiResourceDescriptor {
                group: "kueue.x-k8s.io".into(),
                version: "v1beta2".into(),
                api_version: "kueue.x-k8s.io/v1beta2".into(),
                kind: kind.into(),
                plural: plural.into(),
                namespaced,
                verbs: vec!["get".into(), "list".into(), "watch".into(), "patch".into()],
                is_crd: true,
                category: "Custom Resources".into(),
                printer_columns: Vec::new(),
            });
        }

        descriptors.push(ApiResourceDescriptor {
            group: "keda.sh".into(),
            version: "v1alpha1".into(),
            api_version: "keda.sh/v1alpha1".into(),
            kind: "ScaledObject".into(),
            plural: "scaledobjects".into(),
            namespaced: true,
            verbs: vec!["get".into(), "list".into(), "watch".into(), "patch".into()],
            is_crd: true,
            category: "Custom Resources".into(),
            printer_columns: Vec::new(),
        });

        let mut resources = gpu_resources(&ctx_id, now);
        // Nodes
        for (i, (name, role, ip, health, status)) in [
            (
                "k8s-cp-01",
                "control-plane,etcd",
                "10.24.0.10",
                HealthStatus::Healthy,
                "Ready",
            ),
            (
                "k8s-wk-01",
                "worker",
                "10.24.0.11",
                HealthStatus::Healthy,
                "Ready",
            ),
            (
                "k8s-wk-02",
                "worker",
                "10.24.0.12",
                HealthStatus::Warning,
                "Ready,MemoryPressure",
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let mut r = base_resource(
                &ctx_id,
                "v1",
                "Node",
                "nodes",
                None,
                name,
                &format!("demo-node-{i}"),
                status,
                health,
                now - Duration::days(42),
            );
            r.pod_ip = Some(ip.into());
            r.summary_fields.insert("Roles".into(), role.into());
            r.summary_fields
                .insert("Version".into(), "v1.34.2+wackops".into());
            r.summary_fields
                .insert("CPU Capacity".into(), "16 cores".into());
            r.summary_fields
                .insert("Memory Capacity".into(), "64.0 GiB".into());
            resources.push(r);
        }

        // Namespaces
        let namespaces = vec![
            "default".to_string(),
            "payments".to_string(),
            "monitoring".to_string(),
            "ai-serving".to_string(),
            "empty-sandbox".to_string(),
        ];
        for (i, ns) in namespaces.iter().enumerate() {
            let r = base_resource(
                &ctx_id,
                "v1",
                "Namespace",
                "namespaces",
                None,
                ns,
                &format!("demo-ns-{i}"),
                "Active",
                HealthStatus::Healthy,
                now - Duration::days(30),
            );
            resources.push(r);
        }

        // Deployments, ReplicaSets, Pods, Services, Ingresses, ConfigMaps, Secrets, PVCs, CronJobs, CRs
        let mut dep_checkout = base_resource(
            &ctx_id,
            "apps/v1",
            "Deployment",
            "deployments",
            Some("payments"),
            "checkout-api",
            "demo-dep-checkout",
            "Healthy",
            HealthStatus::Healthy,
            now - Duration::days(12),
        );
        dep_checkout.replicas_desired = Some(2);
        dep_checkout.annotations.insert(
            "argocd.argoproj.io/tracking-id".into(),
            "payments:apps/Deployment:payments/checkout-api".into(),
        );
        dep_checkout.replicas_ready = Some(2);
        dep_checkout.replicas_available = Some(2);
        dep_checkout.replicas_updated = Some(2);
        dep_checkout
            .summary_fields
            .insert("Replicas".into(), "2/2".into());
        dep_checkout
            .summary_fields
            .insert("Strategy".into(), "RollingUpdate".into());
        resources.push(dep_checkout);

        let mut dep_ledger = base_resource(
            &ctx_id,
            "apps/v1",
            "Deployment",
            "deployments",
            Some("payments"),
            "ledger-worker",
            "demo-dep-ledger",
            "Unavailable",
            HealthStatus::Danger,
            now - Duration::days(6),
        );
        dep_ledger.replicas_desired = Some(1);
        dep_ledger.replicas_ready = Some(0);
        dep_ledger.replicas_available = Some(0);
        dep_ledger.replicas_updated = Some(1);
        dep_ledger
            .summary_fields
            .insert("Replicas".into(), "0/1".into());
        dep_ledger
            .summary_fields
            .insert("Strategy".into(), "RollingUpdate".into());
        resources.push(dep_ledger);

        let mut sts_prom = base_resource(
            &ctx_id,
            "apps/v1",
            "StatefulSet",
            "statefulsets",
            Some("monitoring"),
            "prometheus-core",
            "demo-sts-prom",
            "Healthy",
            HealthStatus::Healthy,
            now - Duration::days(20),
        );
        sts_prom.replicas_desired = Some(1);
        sts_prom.replicas_ready = Some(1);
        sts_prom
            .summary_fields
            .insert("Replicas".into(), "1/1".into());
        resources.push(sts_prom);

        let mut cj_reconcile = base_resource(
            &ctx_id,
            "batch/v1",
            "CronJob",
            "cronjobs",
            Some("payments"),
            "nightly-reconcile",
            "demo-cj-reconcile",
            "Scheduled",
            HealthStatus::Healthy,
            now - Duration::days(15),
        );
        cj_reconcile
            .summary_fields
            .insert("Schedule".into(), "0 2 * * *".into());
        cj_reconcile
            .summary_fields
            .insert("Suspended".into(), "No".into());
        resources.push(cj_reconcile);

        // ReplicaSet
        let mut rs_checkout = base_resource(
            &ctx_id,
            "apps/v1",
            "ReplicaSet",
            "replicasets",
            Some("payments"),
            "checkout-api-6f9c8d",
            "demo-rs-checkout",
            "Healthy",
            HealthStatus::Healthy,
            now - Duration::days(4),
        );
        rs_checkout.relations.controller = Some("demo-dep-checkout".into());
        rs_checkout.owner_refs.push(OwnerRefSummary {
            api_version: "apps/v1".into(),
            kind: "Deployment".into(),
            name: "checkout-api".into(),
            uid: "demo-dep-checkout".into(),
        });
        rs_checkout.replicas_desired = Some(2);
        rs_checkout.replicas_ready = Some(2);
        resources.push(rs_checkout);

        // Pods
        let mut pod1 = base_resource(
            &ctx_id,
            "v1",
            "Pod",
            "pods",
            Some("payments"),
            "checkout-api-6f9c8d-a1b2",
            "demo-pod-1",
            "Running",
            HealthStatus::Healthy,
            now - Duration::hours(18),
        );
        pod1.node_name = Some("k8s-wk-01".into());
        pod1.pod_ip = Some("10.42.1.14".into());
        pod1.restarts = Some(0);
        pod1.replicas_ready = Some(1);
        pod1.replicas_desired = Some(1);
        pod1.labels.insert("app".into(), "checkout-api".into());
        pod1.relations.controller = Some("demo-rs-checkout".into());
        pod1.owner_refs.push(OwnerRefSummary {
            api_version: "apps/v1".into(),
            kind: "ReplicaSet".into(),
            name: "checkout-api-6f9c8d".into(),
            uid: "demo-rs-checkout".into(),
        });
        pod1.config_refs.push(ConfigRefTarget {
            kind: "ConfigMap".into(),
            name: "checkout-config".into(),
            provenance_field: "spec.containers[api].envFrom.configMapRef".into(),
        });
        pod1.config_refs.push(ConfigRefTarget {
            kind: "Secret".into(),
            name: "checkout-signing".into(),
            provenance_field: "spec.volumes[].secret.secretName".into(),
        });
        let uses = [
            ("ConfigMap", "checkout-config", UseKind::AtStart),
            ("Secret", "checkout-signing", UseKind::Mounted),
        ];
        pod1.relations.uses = uses
            .map(|(kind, name, how)| Use {
                kind: kind.into(),
                name: name.into(),
                how,
            })
            .into();
        pod1.containers.push(ContainerSummary {
            name: "api".into(),
            image: "ghcr.io/wackops-demo/checkout-api:1.14.2".into(),
            ready: true,
            state: "Running".into(),
            reason: None,
            last_termination: None,
            restarts: 0,
            is_init: false,
            has_memory_limit: true,
            has_cpu_request: true,
            cpu_request: Some("100m".into()),
            cpu_limit: Some("500m".into()),
            memory_request: Some("128Mi".into()),
            memory_limit: Some("512Mi".into()),
        });
        pod1.summary_fields.insert("Ready".into(), "1/1".into());
        pod1.summary_fields.insert("Restarts".into(), "0".into());
        let mut other_pod = pod1.clone();
        other_pod.resource_ref.name = "checkout-api-6f9c8d-c3d4".into();
        other_pod.resource_ref.uid = "demo-pod-1b".into();
        other_pod.node_name = Some("k8s-wk-02".into());
        other_pod.pod_ip = Some("10.42.2.18".into());
        resources.push(pod1.clone());
        resources.push(other_pod);

        let mut pod2 = base_resource(
            &ctx_id,
            "v1",
            "Pod",
            "pods",
            Some("payments"),
            "ledger-worker-7c4d9-x9q2",
            "demo-pod-2",
            "CrashLoopBackOff",
            HealthStatus::Danger,
            now - Duration::hours(2),
        );
        pod2.node_name = Some("k8s-wk-02".into());
        pod2.pod_ip = Some("10.42.2.31".into());
        pod2.restarts = Some(7);
        pod2.replicas_ready = Some(0);
        pod2.replicas_desired = Some(1);
        pod2.labels.insert("app".into(), "ledger-worker".into());
        pod2.relations.controller = Some("demo-dep-ledger".into());
        pod2.owner_refs.push(OwnerRefSummary {
            api_version: "apps/v1".into(),
            kind: "Deployment".into(),
            name: "ledger-worker".into(),
            uid: "demo-dep-ledger".into(),
        });
        pod2.containers.push(ContainerSummary {
            name: "worker".into(),
            image: "ghcr.io/wackops-demo/ledger-worker:latest".into(),
            ready: false,
            state: "Waiting".into(),
            reason: Some("CrashLoopBackOff".into()),
            last_termination: Some(ContainerTermination {
                reason: Some("Error".into()),
                exit_code: Some(1),
                finished_at: Some((now - Duration::minutes(4)).to_rfc3339()),
            }),
            restarts: 7,
            is_init: false,
            has_memory_limit: false,
            has_cpu_request: true,
            cpu_request: Some("100m".into()),
            cpu_limit: None,
            memory_request: Some("128Mi".into()),
            memory_limit: None,
        });
        pod2.summary_fields.insert("Ready".into(), "0/1".into());
        pod2.summary_fields.insert("Restarts".into(), "7".into());
        resources.push(pod2.clone());

        let mut pod3 = base_resource(
            &ctx_id,
            "v1",
            "Pod",
            "pods",
            Some("monitoring"),
            "prometheus-core-0",
            "demo-pod-3",
            "Running",
            HealthStatus::Healthy,
            now - Duration::days(3),
        );
        pod3.node_name = Some("k8s-wk-01".into());
        pod3.pod_ip = Some("10.42.1.48".into());
        pod3.restarts = Some(0);
        pod3.replicas_ready = Some(1);
        pod3.replicas_desired = Some(1);
        pod3.labels.insert("app".into(), "prometheus".into());
        pod3.relations.controller = Some("demo-sts-prom".into());
        pod3.owner_refs.push(OwnerRefSummary {
            api_version: "apps/v1".into(),
            kind: "StatefulSet".into(),
            name: "prometheus-core".into(),
            uid: "demo-sts-prom".into(),
        });
        pod3.containers.push(ContainerSummary {
            name: "prometheus".into(),
            image: "quay.io/prometheus/prometheus:v3.2.0".into(),
            ready: true,
            state: "Running".into(),
            reason: None,
            last_termination: None,
            restarts: 0,
            is_init: false,
            has_memory_limit: true,
            has_cpu_request: true,
            cpu_request: Some("100m".into()),
            cpu_limit: Some("500m".into()),
            memory_request: Some("128Mi".into()),
            memory_limit: Some("512Mi".into()),
        });
        pod3.summary_fields.insert("Ready".into(), "1/1".into());
        pod3.summary_fields.insert("Restarts".into(), "0".into());
        resources.push(pod3.clone());

        let placed = |placed: ResourceSummary| PodTemplate {
            placed,
            waiting: None,
        };
        let pod_templates = BTreeMap::from([
            ("demo-dep-checkout".into(), placed(pod1)),
            ("demo-dep-ledger".into(), placed(pod2)),
            ("demo-sts-prom".into(), placed(pod3)),
            (
                "demo-ai-transcribe".into(),
                gpu_pod(
                    &ctx_id,
                    now,
                    "main",
                    "vllm/vllm-openai:v0.11.0",
                    1,
                    Some("transcribe"),
                ),
            ),
            (
                "demo-ai-finetune-weekly-9k4tz".into(),
                gpu_pod(
                    &ctx_id,
                    now,
                    "trainer",
                    "ghcr.io/wackops-demo/finetune:2.3",
                    4,
                    None,
                ),
            ),
        ]);

        let mut pod_default = base_resource(
            &ctx_id,
            "v1",
            "Pod",
            "pods",
            Some("default"),
            "shared-echo-0",
            "demo-pod-default-a",
            "Running",
            HealthStatus::Healthy,
            now - Duration::hours(5),
        );
        pod_default.node_name = Some("k8s-wk-01".into());
        pod_default.pod_ip = Some("10.42.1.80".into());
        pod_default.restarts = Some(0);
        pod_default.replicas_ready = Some(1);
        pod_default.replicas_desired = Some(1);
        pod_default
            .labels
            .insert("cluster-tag".into(), "primary".into());
        pod_default.containers.push(ContainerSummary {
            name: "echo".into(),
            image: "registry.k8s.io/e2e-test-images/agnhost:2.53".into(),
            ready: true,
            state: "Running".into(),
            reason: None,
            last_termination: None,
            restarts: 0,
            is_init: false,
            has_memory_limit: true,
            has_cpu_request: true,
            cpu_request: Some("100m".into()),
            cpu_limit: Some("500m".into()),
            memory_request: Some("128Mi".into()),
            memory_limit: Some("512Mi".into()),
        });
        pod_default
            .summary_fields
            .insert("Ready".into(), "1/1".into());
        resources.push(pod_default);

        // Services & Ingress
        let mut svc_checkout = base_resource(
            &ctx_id,
            "v1",
            "Service",
            "services",
            Some("payments"),
            "checkout-svc",
            "demo-svc-checkout",
            "ClusterIP",
            HealthStatus::Healthy,
            now - Duration::days(12),
        );
        svc_checkout
            .selector
            .insert("app".into(), "checkout-api".into());
        svc_checkout
            .summary_fields
            .insert("Type".into(), "ClusterIP".into());
        svc_checkout
            .summary_fields
            .insert("Cluster IP".into(), "10.43.88.12".into());
        svc_checkout
            .summary_fields
            .insert("Ports".into(), "8080/TCP".into());
        resources.push(svc_checkout);

        let mut ing_checkout = base_resource(
            &ctx_id,
            "networking.k8s.io/v1",
            "Ingress",
            "ingresses",
            Some("payments"),
            "checkout-ingress",
            "demo-ing-checkout",
            "Routed",
            HealthStatus::Healthy,
            now - Duration::days(12),
        );
        ing_checkout.ingress_backends.push("checkout-svc".into());
        ing_checkout
            .summary_fields
            .insert("Hosts".into(), "checkout.example.internal".into());
        ing_checkout
            .summary_fields
            .insert("Class".into(), "nginx".into());
        resources.push(ing_checkout);

        // ConfigMap & Secret & PVC
        let mut cm = base_resource(
            &ctx_id,
            "v1",
            "ConfigMap",
            "configmaps",
            Some("payments"),
            "checkout-config",
            "demo-cm-1",
            "3 keys",
            HealthStatus::Info,
            now - Duration::days(10),
        );
        cm.summary_fields.insert("Keys".into(), "3".into());
        resources.push(cm);

        let mut sec = base_resource(
            &ctx_id,
            "v1",
            "Secret",
            "secrets",
            Some("payments"),
            "checkout-signing",
            "demo-sec-1",
            "Opaque",
            HealthStatus::Info,
            now - Duration::days(10),
        );
        sec.summary_fields.insert("Type".into(), "Opaque".into());
        sec.summary_fields
            .insert("Keys".into(), "2 (masked)".into());
        resources.push(sec);

        let mut pvc = base_resource(
            &ctx_id,
            "v1",
            "PersistentVolumeClaim",
            "persistentvolumeclaims",
            Some("monitoring"),
            "prom-tsdb-0",
            "demo-pvc-1",
            "Bound",
            HealthStatus::Healthy,
            now - Duration::days(20),
        );
        pvc.summary_fields.insert("Capacity".into(), "50.0 GiB".into());
        pvc.summary_fields
            .insert("StorageClass".into(), "local-path".into());
        resources.push(pvc);

        // Custom Resource instances (ArgoCD Applications)
        let mut cr1 = base_resource(
            &ctx_id,
            "argoproj.io/v1alpha1",
            "Application",
            "applications",
            Some("payments"),
            "payments-prod",
            "demo-cr-1",
            "Synced",
            HealthStatus::Healthy,
            now - Duration::days(10),
        );
        cr1.summary_fields.insert("Sync".into(), "Synced".into());
        resources.push(cr1);

        let mut cr2 = base_resource(
            &ctx_id,
            "argoproj.io/v1alpha1",
            "Application",
            "applications",
            Some("monitoring"),
            "observability-stack",
            "demo-cr-2",
            "OutOfSync",
            HealthStatus::Warning,
            now - Duration::days(8),
        );
        cr2.summary_fields.insert("Sync".into(), "OutOfSync".into());
        resources.push(cr2);

        let events = vec![
            EventSummary {
                uid: "demo-ev-1".into(),
                event_type: "Warning".into(),
                reason: "BackOff".into(),
                message:
                    "Back-off restarting failed container worker in pod ledger-worker-7c4d9-x9q2"
                        .into(),
                count: 14,
                first_seen: Some((now - Duration::minutes(42)).to_rfc3339()),
                last_seen: Some((now - Duration::minutes(2)).to_rfc3339()),
                involved_kind: "Pod".into(),
                involved_name: "ledger-worker-7c4d9-x9q2".into(),
                involved_namespace: Some("payments".into()),
                source_component: Some("kubelet".into()),
                involved_api_version: Some("v1".into()),
                involved_uid: None,
                is_series: false,
            },
            EventSummary {
                uid: "demo-ev-2".into(),
                event_type: "Normal".into(),
                reason: "Scaled".into(),
                message: "Scaled up replica set checkout-api-6f9c8d to 2".into(),
                count: 1,
                first_seen: Some((now - Duration::hours(18)).to_rfc3339()),
                last_seen: Some((now - Duration::hours(18)).to_rfc3339()),
                involved_kind: "Deployment".into(),
                involved_name: "checkout-api".into(),
                involved_namespace: Some("payments".into()),
                source_component: Some("deployment-controller".into()),
                involved_api_version: Some("apps/v1".into()),
                involved_uid: None,
                is_series: false,
            },
        ];

        let helm_releases = vec![
            HelmReleaseSummary {
                name: "kube-prometheus-stack".into(),
                namespace: "monitoring".into(),
                revision: 6,
                status: "deployed".into(),
                chart_name: "kube-prometheus-stack".into(),
                chart_version: "70.3.0".into(),
                app_version: "v0.81.0".into(),
                updated_at: Some((now - Duration::days(3)).to_rfc3339()),
                description: "Upgrade complete".into(),
                notes: Some("Prometheus is running in namespace monitoring.".into()),
                values_json: Some("{\n  \"prometheus\": { \"retention\": \"15d\" }\n}".into()),
                manifest_yaml: Some(
                    "apiVersion: v1\nkind: Service\nmetadata:\n  name: prometheus-operated\n"
                        .into(),
                ),
            },
            HelmReleaseSummary {
                name: "checkout-chart".into(),
                namespace: "payments".into(),
                revision: 12,
                status: "deployed".into(),
                chart_name: "checkout-service".into(),
                chart_version: "2.4.1".into(),
                app_version: "1.14.2".into(),
                updated_at: Some((now - Duration::hours(18)).to_rfc3339()),
                description: "Upgrade complete".into(),
                notes: Some("Checkout API serving on port 8080.".into()),
                values_json: Some("{\n  \"replicaCount\": 2\n}".into()),
                manifest_yaml: Some(
                    "apiVersion: apps/v1\nkind: Deployment\nmetadata:\n  name: checkout-api\n"
                        .into(),
                ),
            },
        ];

        let mut config_maps = BTreeMap::new();
        let mut cm_data = BTreeMap::new();
        cm_data.insert("LOG_LEVEL".into(), "info".into());
        cm_data.insert("CURRENCY_DEFAULT".into(), "USD".into());
        cm_data.insert("RETRY_MAX_MS".into(), "2500".into());
        config_maps.insert(("payments".into(), "checkout-config".into()), cm_data);

        let mut secrets = BTreeMap::new();
        let mut sec_data = BTreeMap::new();
        sec_data.insert("SIGNING_KEY_ID".into(), "demo-key-2026-q4".into());
        sec_data.insert(
            "WEBHOOK_SALT".into(),
            "demo-only-non-production-value".into(),
        );
        secrets.insert(("payments".into(), "checkout-signing".into()), sec_data);

        Self {
            context: ContextInfo {
                id: ctx_id,
                name: "Demo Sandbox (Primary)".into(),
                cluster_name: "demo-sandbox-primary".into(),
                server: "local://demo-fixture-primary".into(),
                default_namespace: Some("payments".into()),
                auth_mode: AuthMode::ClientCert,
                insecure_tls: false,
                source_path: "Built-in local demo fixture (opt-in)".into(),
                is_current: false,
                is_demo: true,
                kubernetes_version: Some("v1.34.2+demo".into()),
                connection_state: RequestState::Live,
                last_contact_at: Some(now),
                last_error: None,
            },
            namespaces,
            descriptors,
            resources,
            events,
            helm_releases,
            config_maps,
            secrets,
            rbac_restricted: false,
            simulated_offline: false,
            pod_templates,
            pods_started: 0,
        }
    }

    pub fn restricted() -> Self {
        let mut base = Self::primary();
        let ctx_id = ContextId::new(DEMO_CTX_RESTRICTED);
        base.context.id = ctx_id.clone();
        base.context.name = "Demo Sandbox (Restricted RBAC)".into();
        base.context.cluster_name = "demo-sandbox-restricted".into();
        base.context.server = "local://demo-fixture-restricted".into();
        base.rbac_restricted = true;
        for r in &mut base.resources {
            r.resource_ref.context_id = ctx_id.clone();
            if r.resource_ref.name == "shared-echo-0" {
                r.labels.insert("cluster-tag".into(), "restricted".into());
                r.pod_ip = Some("10.99.4.80".into());
            }
        }
        base
    }

    pub fn detail_for(&self, target: &ResourceRef) -> Option<ResourceDetail> {
        let summary = self
            .resources
            .iter()
            .find(|r| {
                r.resource_ref.uid == target.uid
                    || (r.resource_ref.kind == target.kind
                        && r.resource_ref.name == target.name
                        && r.resource_ref.namespace == target.namespace)
            })?
            .clone();

        let ns = summary.resource_ref.namespace.clone().unwrap_or_default();
        let config_data = if summary.resource_ref.kind == "ConfigMap" {
            self.config_maps
                .get(&(ns.clone(), summary.resource_ref.name.clone()))
                .cloned()
        } else {
            None
        };
        let secret_keys = if summary.resource_ref.kind == "Secret" {
            self.secrets
                .get(&(ns.clone(), summary.resource_ref.name.clone()))
                .map(|m| {
                    m.iter()
                        .map(|(k, v)| MaskedSecretKey {
                            key: k.clone(),
                            byte_length: v.len(),
                            masked: true,
                        })
                        .collect()
                })
        } else {
            None
        };

        let events: Vec<EventSummary> = self
            .events
            .iter()
            .filter(|e| {
                e.involved_name == summary.resource_ref.name
                    && e.involved_kind == summary.resource_ref.kind
            })
            .cloned()
            .collect();

        let mut yaml = format!(
            "apiVersion: {}\nkind: {}\nmetadata:\n  name: {}\n  namespace: {}\n  uid: {}\n  resourceVersion: \"{}\"\nstatus:\n  phase: {}\n",
            summary.resource_ref.api_version,
            summary.resource_ref.kind,
            summary.resource_ref.name,
            summary
                .resource_ref
                .namespace
                .as_deref()
                .unwrap_or("cluster-scoped"),
            summary.resource_ref.uid,
            summary
                .resource_ref
                .resource_version
                .as_deref()
                .unwrap_or("1"),
            summary.status_label
        );
        if let Some(replicas) = summary.replicas_desired {
            yaml += &format!("spec:\n  replicas: {replicas}\n");
        }
        if let Some(schedule) = summary.summary_fields.get("Schedule") {
            let suspend = is_suspended(&summary);
            yaml += &format!("spec:\n  schedule: \"{schedule}\"\n  suspend: {suspend}\n");
        }

        let conditions = vec![ConditionSummary {
            condition_type: "Ready".into(),
            status: if summary.health == HealthStatus::Healthy {
                "True".into()
            } else {
                "False".into()
            },
            reason: Some(summary.status_label.clone()),
            message: Some(format!(
                "Demo fixture state for {}",
                summary.resource_ref.name
            )),
            last_transition_time: summary.created_at.map(|t| t.to_rfc3339()),
        }];

        let metrics_note = if matches!(
            summary.resource_ref.kind.as_str(),
            "Node" | "Pod" | "Deployment" | "StatefulSet" | "DaemonSet" | "ReplicaSet"
        ) {
            "Metrics unavailable in demo fixture (never reported as 0%)".into()
        } else {
            String::new()
        };

        Some(ResourceDetail {
            gitops_owner: summary.gitops_owner(),
            uses_gpu: uses_gpu(&summary),
            summary,
            yaml,
            conditions,
            events,
            events_error: None,
            secret_keys,
            config_data,
            metrics_note,
        })
    }

    pub fn rbac_for(&self, verb: &str, resource: &str) -> RbacVerdict {
        if !self.rbac_restricted {
            return RbacVerdict::Allowed;
        }
        if matches!(verb, "get" | "list" | "watch") && resource != "secrets" {
            RbacVerdict::Allowed
        } else {
            RbacVerdict::Denied {
                reason: format!(
                    "Restricted demo ServiceAccount is forbidden to '{verb}' resource '{resource}'."
                ),
            }
        }
    }

    pub fn helm_list(&self, scope: &NamespaceScope) -> Result<HelmListResult, String> {
        if self.rbac_restricted {
            return Err("403 Forbidden: Restricted ServiceAccount cannot list Secrets for Helm v3 release discovery.".into());
        }
        let releases = self
            .helm_releases
            .iter()
            .filter(|r| scope.matches_namespace(Some(&r.namespace)))
            .cloned()
            .collect();
        Ok(HelmListResult {
            releases,
            decode_warnings: Vec::new(),
            mode_label: "View-only (Demo fixture Helm v3 releases)".into(),
        })
    }

    pub fn helm_revisions(
        &self,
        namespace: &str,
        release_name: &str,
    ) -> Result<Vec<HelmReleaseSummary>, String> {
        if self.rbac_restricted {
            return Err("403 Forbidden: Restricted ServiceAccount cannot list Secrets for Helm v3 release revisions.".into());
        }
        let Some(latest) = self
            .helm_releases
            .iter()
            .find(|r| r.namespace == namespace && r.name == release_name)
            .cloned()
        else {
            return Ok(Vec::new());
        };
        let mut out = vec![latest.clone()];
        if latest.revision > 1 {
            let mut prev = latest.clone();
            prev.revision = latest.revision - 1;
            prev.status = "superseded".into();
            prev.description = "Previous revision (demo fixture)".into();
            prev.chart_version = format!("{}-prev", latest.chart_version);
            prev.values_json = Some(
                serde_json::json!({
                    "replicaCount": 1,
                    "image": { "tag": "1.13.0" }
                })
                .to_string(),
            );
            prev.manifest_yaml = Some(format!(
                "apiVersion: apps/v1\nkind: Deployment\nmetadata:\n  name: {}\n  namespace: {}\nspec:\n  replicas: 1\n",
                latest.name, latest.namespace
            ));
            out.push(prev);
        }
        Ok(out)
    }
}

/// A GPU node with a model that runs, one that still starts and a job that does not fit. These are
/// Kubernetes objects that go through the same code as the ones of a real cluster.
fn gpu_resources(ctx_id: &ContextId, now: DateTime<Utc>) -> Vec<ResourceSummary> {
    let ago = |seconds: i64| (now - Duration::seconds(seconds)).to_rfc3339();
    let meta = |name: &str, labels: Value| {
        json!({
            "name": name, "namespace": "ai-serving", "uid": format!("demo-ai-{name}"),
            "creationTimestamp": ago(3 * 86_400), "resourceVersion": "1001", "labels": labels
        })
    };
    let resources = |gpus: u32| {
        json!({
            "requests": { "cpu": "4", "memory": "32Gi", "nvidia.com/gpu": gpus.to_string() },
            "limits": { "memory": "64Gi", "nvidia.com/gpu": gpus.to_string() }
        })
    };
    let copied = |name: &str, start: i64, end: i64| {
        json!({ "name": name, "image": "ghcr.io/wackops-demo/model-copy:1.2", "ready": true, "restartCount": 0,
            "state": { "terminated": { "exitCode": 0, "reason": "Completed",
                "startedAt": ago(start), "finishedAt": ago(end) } } })
    };
    let service = |name: &str, ready: &str| {
        let mut metadata = meta(name, json!({}));
        metadata["annotations"] = json!({ "argocd.argoproj.io/tracking-id":
            format!("ai-models:serving.kserve.io/InferenceService:ai-serving/{name}") });
        (
            "InferenceService",
            json!({
                "metadata": metadata,
                "status": { "conditions": [{ "type": "Ready", "status": ready }] }
            }),
        )
    };
    let gpus = json!({ "cpu": "64", "memory": "528Gi", "nvidia.com/gpu": "4" });
    let objects = [
        (
            "Node",
            json!({
                "metadata": {
                    "name": "k8s-gpu-01", "uid": "demo-node-gpu", "resourceVersion": "1001",
                    "creationTimestamp": ago(42 * 86_400),
                    "labels": {
                        "nvidia.com/gpu.present": "true",
                        "nvidia.com/gpu.product": "NVIDIA-A100-SXM4-80GB",
                        "nvidia.com/gpu.family": "ampere",
                        "nvidia.com/gpu.memory": "81920",
                        "nvidia.com/gpu.count": "4",
                        "nvidia.com/gpu.replicas": "1",
                        "nvidia.com/gpu.sharing-strategy": "none",
                        "nvidia.com/cuda.driver-version.full": "580.95.05",
                        "nvidia.com/cuda.runtime-version.full": "13.0"
                    }
                },
                "status": {
                    "capacity": gpus, "allocatable": gpus,
                    "nodeInfo": { "kubeletVersion": "v1.34.2+wackops" },
                    "addresses": [{ "type": "InternalIP", "address": "10.24.0.21" }],
                    "conditions": [{ "type": "Ready", "status": "True" }]
                }
            }),
        ),
        service("chat-70b", "True"),
        service("embeddings", "False"),
        (
            "Deployment",
            json!({
                "metadata": meta("transcribe", json!({})),
                "spec": {
                    "replicas": 0, "selector": { "matchLabels": { "app": "transcribe" } },
                    "template": { "metadata": { "labels": { "app": "transcribe" } }, "spec": { "containers": [
                        { "name": "main", "image": "vllm/vllm-openai:v0.11.0", "resources": resources(1) }
                    ] } }
                },
                "status": {}
            }),
        ),
        (
            "ClusterQueue",
            json!({
                "metadata": { "name": "training", "uid": "demo-queue-training", "resourceVersion": "1001",
                    "creationTimestamp": ago(20 * 86_400) },
                "spec": { "resourceGroups": [{ "coveredResources": ["nvidia.com/gpu"], "flavors": [
                    { "name": "a100", "resources": [{ "name": "nvidia.com/gpu", "nominalQuota": "1" }] }
                ] }] },
                "status": {
                    "pendingWorkloads": 1, "admittedWorkloads": 0,
                    "flavorsUsage": [{ "name": "a100", "resources": [{ "name": "nvidia.com/gpu", "total": "0", "borrowed": "0" }] }],
                    "conditions": [{ "type": "Active", "status": "True", "reason": "Ready", "message": "Can admit new workloads" }]
                }
            }),
        ),
        (
            "LocalQueue",
            json!({
                "metadata": meta("research", json!({})),
                "spec": { "clusterQueue": "training" },
                "status": {
                    "pendingWorkloads": 1, "admittedWorkloads": 0,
                    "conditions": [{ "type": "Active", "status": "True", "reason": "Ready", "message": "Can submit new workloads to localQueue" }]
                }
            }),
        ),
        (
            "Workload",
            json!({
                "metadata": meta("job-evaluate-7d2f1", json!({})),
                "spec": { "queueName": "research", "podSets": [
                    { "name": "main", "count": 1, "template": { "spec": { "containers": [{ "name": "main", "resources": resources(2) }] } } }
                ] },
                "status": { "conditions": [{ "type": "QuotaReserved", "status": "False", "reason": "Pending",
                    "message": "couldn't assign flavors to pod set main: insufficient quota for nvidia.com/gpu in flavor a100, request > maximum capacity (2 > 1)" }] }
            }),
        ),
        (
            "ScaledObject",
            json!({
                "metadata": { "name": "transcribe", "namespace": "ai-serving", "uid": "demo-scaler-transcribe",
                    "creationTimestamp": ago(3 * 86_400), "resourceVersion": "1001" },
                "spec": {
                    "scaleTargetRef": { "name": "transcribe" }, "minReplicaCount": 0, "maxReplicaCount": 2,
                    "triggers": [{ "type": "prometheus" }]
                },
                "status": { "conditions": [
                    { "type": "Ready", "status": "True", "reason": "ScaledObjectReady" },
                    { "type": "Active", "status": "False", "reason": "ScalerNotActive" }
                ] }
            }),
        ),
        (
            "Pod",
            json!({
                "metadata": meta("chat-70b-predictor-5d9f7c-x2kqp", json!({ "serving.kserve.io/inferenceservice": "chat-70b" })),
                "spec": {
                    "nodeName": "k8s-gpu-01", "runtimeClassName": "nvidia",
                    "initContainers": [{ "name": "storage-initializer" }],
                    "containers": [{ "name": "kserve-container", "image": "vllm/vllm-openai:v0.11.0", "resources": resources(2) }]
                },
                "status": {
                    "phase": "Running", "podIP": "10.42.3.8",
                    "initContainerStatuses": [copied("storage-initializer", 86_400, 86_214)],
                    "containerStatuses": [{ "name": "kserve-container", "image": "vllm/vllm-openai:v0.11.0", "ready": true, "restartCount": 0,
                        "state": { "running": { "startedAt": ago(86_212) } } }],
                    "conditions": [{ "type": "Ready", "status": "True", "lastTransitionTime": ago(86_117) }]
                }
            }),
        ),
        (
            "Pod",
            json!({
                "metadata": meta("embeddings-predictor-84b6d9-7hwzn", json!({ "serving.kserve.io/inferenceservice": "embeddings" })),
                "spec": {
                    "nodeName": "k8s-gpu-01", "runtimeClassName": "nvidia",
                    "initContainers": [{ "name": "storage-initializer" }],
                    "containers": [{ "name": "kserve-container", "image": "vllm/vllm-openai:v0.11.0", "resources": resources(1) }]
                },
                "status": {
                    "phase": "Running", "podIP": "10.42.3.9",
                    "initContainerStatuses": [copied("storage-initializer", 52, 41)],
                    "containerStatuses": [{ "name": "kserve-container", "image": "vllm/vllm-openai:v0.11.0", "ready": false, "restartCount": 0,
                        "state": { "running": { "startedAt": ago(39) } } }],
                    "conditions": [{ "type": "Ready", "status": "False" }]
                }
            }),
        ),
        (
            "Pod",
            json!({
                "metadata": meta("finetune-weekly-9k4tz", json!({})),
                "spec": { "containers": [{ "name": "trainer", "image": "ghcr.io/wackops-demo/finetune:2.3", "resources": resources(4) }] },
                "status": {
                    "phase": "Pending",
                    "conditions": [{ "type": "PodScheduled", "status": "False", "reason": "Unschedulable",
                        "message": "0/4 nodes are available: 1 Insufficient nvidia.com/gpu, 3 node(s) didn't match Pod's node affinity/selector." }]
                }
            }),
        ),
        (
            "Pod",
            json!({
                "metadata": {
                    "name": "nvidia-device-plugin-daemonset-q8vmd", "namespace": "monitoring", "uid": "demo-ai-device-plugin",
                    "creationTimestamp": ago(42 * 86_400), "resourceVersion": "1001",
                    "ownerReferences": [{ "apiVersion": "apps/v1", "kind": "DaemonSet", "name": "nvidia-device-plugin-daemonset", "uid": "demo-ds-device-plugin", "controller": true }]
                },
                "spec": { "nodeName": "k8s-gpu-01", "containers": [{ "name": "plugin", "image": "nvcr.io/nvidia/k8s-device-plugin:v0.18.0",
                    "resources": { "requests": { "cpu": "50m" }, "limits": { "memory": "128Mi" } } }] },
                "status": {
                    "phase": "Running", "podIP": "10.42.3.2",
                    "conditions": [{ "type": "Ready", "status": "True" }],
                    "containerStatuses": [{ "name": "plugin", "image": "nvcr.io/nvidia/k8s-device-plugin:v0.18.0", "ready": true, "restartCount": 0,
                        "state": { "running": { "startedAt": ago(42 * 86_400) } } }]
                }
            }),
        ),
        (
            "Pod",
            json!({
                "metadata": {
                    "name": "nvidia-dcgm-exporter-7c2lx", "namespace": "monitoring", "uid": "demo-ai-dcgm-exporter",
                    "creationTimestamp": ago(42 * 86_400), "resourceVersion": "1001",
                    "ownerReferences": [{ "apiVersion": "apps/v1", "kind": "DaemonSet", "name": "nvidia-dcgm-exporter", "uid": "demo-ds-dcgm-exporter", "controller": true }]
                },
                "spec": { "nodeName": "k8s-gpu-01", "containers": [{ "name": "exporter", "image": "nvcr.io/nvidia/k8s/dcgm-exporter:4.7.0-4.9.0-distroless",
                    "resources": { "requests": { "cpu": "50m" }, "limits": { "memory": "128Mi" } } }] },
                "status": {
                    "phase": "Running", "podIP": "10.42.3.3",
                    "conditions": [{ "type": "Ready", "status": "True" }],
                    "containerStatuses": [{ "name": "exporter", "image": "nvcr.io/nvidia/k8s/dcgm-exporter:4.7.0-4.9.0-distroless", "ready": true, "restartCount": 0,
                        "state": { "running": { "startedAt": ago(42 * 86_400) } } }]
                }
            }),
        ),
    ];
    objects
        .into_iter()
        .map(|(kind, object)| {
            let (api_version, plural) = match kind {
                "Node" => ("v1", "nodes"),
                "Pod" => ("v1", "pods"),
                "Deployment" => ("apps/v1", "deployments"),
                "ScaledObject" => ("keda.sh/v1alpha1", "scaledobjects"),
                "ClusterQueue" => ("kueue.x-k8s.io/v1beta2", "clusterqueues"),
                "LocalQueue" => ("kueue.x-k8s.io/v1beta2", "localqueues"),
                "Workload" => ("kueue.x-k8s.io/v1beta2", "workloads"),
                _ => ("serving.kserve.io/v1beta1", "inferenceservices"),
            };
            let object = serde_json::from_value(object).expect("demo objects are valid");
            project_dynamic_object(ctx_id, api_version, kind, plural, &object)
        })
        .collect()
}

/// A Pod of a Deployment, or one of its own, with and without a node.
fn gpu_pod(
    ctx_id: &ContextId,
    now: DateTime<Utc>,
    container: &str,
    image: &str,
    gpus: u32,
    deployment: Option<&str>,
) -> PodTemplate {
    let pod = |status: Value, node: Option<&str>| {
        let resources = json!({ "nvidia.com/gpu": gpus.to_string(), "memory": "32Gi" });
        let mut object = json!({
            "metadata": {
                "name": "new", "namespace": "ai-serving", "uid": "new",
                "creationTimestamp": now.to_rfc3339(), "resourceVersion": "1001"
            },
            "spec": { "nodeName": node, "containers": [{ "name": container, "image": image,
                "resources": { "requests": resources, "limits": resources } }] },
            "status": status
        });
        if let Some(name) = deployment {
            object["metadata"]["name"] = json!(format!("{name}-7b9f4c-new"));
            object["metadata"]["labels"] = json!({ "app": name });
            object["metadata"]["ownerReferences"] = json!([{ "apiVersion": "apps/v1", "kind": "Deployment",
                "name": name, "uid": format!("demo-ai-{name}"), "controller": true }]);
        }
        let object = serde_json::from_value(object).expect("demo objects are valid");
        project_dynamic_object(ctx_id, "v1", "Pod", "pods", &object)
    };
    let running = json!({
        "phase": "Running", "podIP": "10.42.3.10",
        "conditions": [{ "type": "Ready", "status": "True", "lastTransitionTime": now.to_rfc3339() }],
        "containerStatuses": [{ "name": container, "image": image, "ready": true, "restartCount": 0,
            "state": { "running": { "startedAt": now.to_rfc3339() } } }]
    });
    let waiting = json!({
        "phase": "Pending",
        "conditions": [{ "type": "PodScheduled", "status": "False", "reason": "Unschedulable",
            "message": "0/4 nodes are available: 4 Insufficient nvidia.com/gpu." }]
    });
    PodTemplate {
        placed: pod(running, Some("k8s-gpu-01")),
        waiting: Some(pod(waiting, None)),
    }
}

#[allow(clippy::too_many_arguments)]
fn base_resource(
    ctx_id: &ContextId,
    api_version: &str,
    kind: &str,
    plural: &str,
    namespace: Option<&str>,
    name: &str,
    uid: &str,
    status: &str,
    health: HealthStatus,
    created: chrono::DateTime<Utc>,
) -> ResourceSummary {
    ResourceSummary {
        resource_ref: ResourceRef {
            context_id: ctx_id.clone(),
            api_version: api_version.into(),
            kind: kind.into(),
            plural: plural.into(),
            namespace: namespace.map(String::from),
            name: name.into(),
            uid: uid.into(),
            resource_version: Some("1001".into()),
        },
        status_label: status.into(),
        health,
        created_at: Some(created),
        ready_since: None,
        age_seconds: Some((Utc::now() - created).num_seconds().max(0)),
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
        relations: Default::default(),
        gpu: None,
    }
}
