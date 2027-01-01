use chrono::{Duration, Utc};
use std::collections::BTreeMap;
use wackops_domain::{
    ApiResourceDescriptor, AuthMode, ConditionSummary, ConfigRefTarget, ContainerSummary,
    ContainerTermination, ContextId, ContextInfo, EventSummary, HealthStatus, HelmListResult,
    HelmReleaseSummary, MaskedSecretKey, NamespaceScope, OwnerRefSummary, RbacVerdict,
    RequestState, ResourceDetail, ResourceRef, ResourceSummary,
};
use wackops_kube::client::standard_descriptors;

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
}

impl DemoCluster {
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

        let mut resources = Vec::new();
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
            "Progressing",
            HealthStatus::Warning,
            now - Duration::days(6),
        );
        dep_ledger.replicas_desired = Some(2);
        dep_ledger.replicas_ready = Some(1);
        dep_ledger.replicas_available = Some(1);
        dep_ledger.replicas_updated = Some(2);
        dep_ledger
            .summary_fields
            .insert("Replicas".into(), "1/2".into());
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
        resources.push(pod1);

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
        resources.push(pod2);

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
        resources.push(pod3);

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
                involved_api_version: None,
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
                involved_api_version: None,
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

        let yaml = format!(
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
    }
}
