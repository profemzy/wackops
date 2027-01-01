pub mod ai;
pub mod gpu;
pub use ai::*;
pub use gpu::*;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ContextId(pub String);

impl ContextId {
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Generation(pub u64);

impl Generation {
    pub fn next(self) -> Self {
        Self(self.0.saturating_add(1))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum NamespaceScope {
    AllNamespaces,
    Single { namespace: String },
    ClusterScoped,
}

impl NamespaceScope {
    pub fn label(&self) -> String {
        match self {
            Self::AllNamespaces => "All namespaces".to_string(),
            Self::Single { namespace } => namespace.clone(),
            Self::ClusterScoped => "Cluster-scoped".to_string(),
        }
    }

    pub fn matches_namespace(&self, resource_namespace: Option<&str>) -> bool {
        match self {
            Self::AllNamespaces => true,
            Self::ClusterScoped => resource_namespace.is_none(),
            Self::Single { namespace } => match resource_namespace {
                Some(ns) => ns == namespace,
                None => true,
            },
        }
    }

    pub fn namespace_filter(&self) -> Option<&str> {
        match self {
            Self::Single { namespace } => Some(namespace.as_str()),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestState {
    Idle,
    Loading,
    Live,
    Refreshing,
    Stale,
    Offline,
    Unauthorized,
    NotFound,
    Error,
}

impl RequestState {
    pub fn allows_numeric_count(self) -> bool {
        matches!(self, Self::Live | Self::Refreshing | Self::Stale)
    }

    pub fn allows_writes(self) -> bool {
        matches!(self, Self::Live | Self::Refreshing)
    }

    pub fn is_failure(self) -> bool {
        matches!(
            self,
            Self::Offline | Self::Unauthorized | Self::NotFound | Self::Error
        )
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ErrorDetail {
    pub code: String,
    pub message: String,
    pub http_status: Option<u16>,
    pub retryable: bool,
    pub next_step: Option<String>,
    pub correlation_id: String,
}

impl ErrorDetail {
    pub fn new(
        code: impl Into<String>,
        message: impl Into<String>,
        http_status: Option<u16>,
        retryable: bool,
        next_step: Option<String>,
    ) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            http_status,
            retryable,
            next_step,
            correlation_id: Uuid::new_v4().to_string(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScopedResponse<T> {
    pub context_id: ContextId,
    pub generation: Generation,
    pub scope: NamespaceScope,
    pub state: RequestState,
    pub data: Option<T>,
    pub last_success_at: Option<DateTime<Utc>>,
    pub error: Option<ErrorDetail>,
    pub duration_ms: u64,
}

impl<T> ScopedResponse<T> {
    pub fn live(
        context_id: ContextId,
        generation: Generation,
        scope: NamespaceScope,
        data: T,
        duration_ms: u64,
    ) -> Self {
        Self {
            context_id,
            generation,
            scope,
            state: RequestState::Live,
            data: Some(data),
            last_success_at: Some(Utc::now()),
            error: None,
            duration_ms,
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn failure(
        context_id: ContextId,
        generation: Generation,
        scope: NamespaceScope,
        state: RequestState,
        error: ErrorDetail,
        stale_data: Option<T>,
        last_success_at: Option<DateTime<Utc>>,
        duration_ms: u64,
    ) -> Self {
        Self {
            context_id,
            generation,
            scope,
            state,
            data: stale_data,
            last_success_at,
            error: Some(error),
            duration_ms,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AuthMode {
    ClientCert,
    BearerToken,
    ExecPlugin,
    Oidc,
    Basic,
    Unknown,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextInfo {
    pub id: ContextId,
    pub name: String,
    pub cluster_name: String,
    pub server: String,
    pub default_namespace: Option<String>,
    pub auth_mode: AuthMode,
    pub insecure_tls: bool,
    pub source_path: String,
    pub is_current: bool,
    pub is_demo: bool,
    pub kubernetes_version: Option<String>,
    pub connection_state: RequestState,
    pub last_contact_at: Option<DateTime<Utc>>,
    pub last_error: Option<ErrorDetail>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrinterColumnSpec {
    pub name: String,
    pub json_path: String,
    #[serde(default)]
    pub col_type: String,
    #[serde(default)]
    pub priority: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApiResourceDescriptor {
    pub group: String,
    pub version: String,
    pub api_version: String,
    pub kind: String,
    pub plural: String,
    pub namespaced: bool,
    pub verbs: Vec<String>,
    pub is_crd: bool,
    pub category: String,
    #[serde(default)]
    pub printer_columns: Vec<PrinterColumnSpec>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResourceRef {
    pub context_id: ContextId,
    pub api_version: String,
    pub kind: String,
    pub plural: String,
    pub namespace: Option<String>,
    pub name: String,
    pub uid: String,
    pub resource_version: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HealthStatus {
    Healthy,
    Warning,
    Danger,
    Info,
    Unknown,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OwnerRefSummary {
    pub api_version: String,
    pub kind: String,
    pub name: String,
    pub uid: String,
}

/// How a container's previous run ended.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContainerTermination {
    pub reason: Option<String>,
    pub exit_code: Option<i64>,
    pub finished_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContainerSummary {
    pub name: String,
    pub image: String,
    pub ready: bool,
    pub state: String,
    pub reason: Option<String>,
    #[serde(default)]
    pub last_termination: Option<ContainerTermination>,
    pub restarts: i32,
    pub is_init: bool,
    pub has_memory_limit: bool,
    pub has_cpu_request: bool,
    #[serde(default)]
    pub cpu_request: Option<String>,
    #[serde(default)]
    pub cpu_limit: Option<String>,
    #[serde(default)]
    pub memory_request: Option<String>,
    #[serde(default)]
    pub memory_limit: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResourceSummary {
    pub resource_ref: ResourceRef,
    pub status_label: String,
    pub health: HealthStatus,
    pub created_at: Option<DateTime<Utc>>,
    /// Since when a Pod is ready. `None` while it is not, and for other kinds.
    #[serde(skip)]
    pub ready_since: Option<DateTime<Utc>>,
    pub age_seconds: Option<i64>,
    pub labels: BTreeMap<String, String>,
    pub annotations: BTreeMap<String, String>,
    pub owner_refs: Vec<OwnerRefSummary>,
    pub summary_fields: BTreeMap<String, String>,
    pub replicas_desired: Option<i32>,
    pub replicas_ready: Option<i32>,
    pub replicas_available: Option<i32>,
    pub replicas_updated: Option<i32>,
    pub restarts: Option<i32>,
    pub node_name: Option<String>,
    pub pod_ip: Option<String>,
    pub containers: Vec<ContainerSummary>,
    pub selector: BTreeMap<String, String>,
    pub config_refs: Vec<ConfigRefTarget>,
    pub ingress_backends: Vec<String>,
    #[serde(skip)]
    pub gpu: Option<GpuFacts>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitOpsOwnership {
    pub tool: String,
    pub indicator: String,
}

pub fn detect_gitops_owner(
    labels: &BTreeMap<String, String>,
    annotations: &BTreeMap<String, String>,
) -> Option<GitOpsOwnership> {
    for (k, v) in annotations.iter().chain(labels.iter()) {
        if k.starts_with("argocd.argoproj.io/") {
            return Some(GitOpsOwnership {
                tool: "Argo CD".to_string(),
                indicator: format!("{k}={v}"),
            });
        }
        if k.starts_with("kustomize.toolkit.fluxcd.io/") || k.starts_with("helm.toolkit.fluxcd.io/")
        {
            return Some(GitOpsOwnership {
                tool: "Flux".to_string(),
                indicator: format!("{k}={v}"),
            });
        }
        if k == "objectset.rio.cattle.io/id" {
            return Some(GitOpsOwnership {
                tool: "Fleet / Rancher".to_string(),
                indicator: format!("{k}={v}"),
            });
        }
    }
    if let Some(release) = annotations.get("meta.helm.sh/release-name") {
        return Some(GitOpsOwnership {
            tool: "Helm".to_string(),
            indicator: format!("meta.helm.sh/release-name={release}"),
        });
    }
    if labels
        .get("app.kubernetes.io/managed-by")
        .is_some_and(|v| v.eq_ignore_ascii_case("helm"))
    {
        return Some(GitOpsOwnership {
            tool: "Helm".to_string(),
            indicator: "app.kubernetes.io/managed-by=Helm".to_string(),
        });
    }
    None
}

impl ResourceSummary {
    pub fn gitops_owner(&self) -> Option<GitOpsOwnership> {
        detect_gitops_owner(&self.labels, &self.annotations)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigRefTarget {
    pub kind: String,
    pub name: String,
    pub provenance_field: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConditionSummary {
    pub condition_type: String,
    pub status: String,
    pub reason: Option<String>,
    pub message: Option<String>,
    pub last_transition_time: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MaskedSecretKey {
    pub key: String,
    pub byte_length: usize,
    pub masked: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EventSummary {
    pub uid: String,
    pub event_type: String,
    pub reason: String,
    pub message: String,
    pub count: i32,
    pub first_seen: Option<String>,
    pub last_seen: Option<String>,
    pub involved_kind: String,
    pub involved_name: String,
    pub involved_namespace: Option<String>,
    pub source_component: Option<String>,
    #[serde(skip)]
    pub involved_api_version: Option<String>,
    #[serde(skip)]
    pub involved_uid: Option<String>,
    /// The source counts repeats in a series, and can take 30 minutes to report them.
    #[serde(skip)]
    pub is_series: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResourceDetail {
    pub summary: ResourceSummary,
    pub yaml: String,
    pub conditions: Vec<ConditionSummary>,
    pub events: Vec<EventSummary>,
    /// Why `events` is empty when they could not be read.
    #[serde(default)]
    pub events_error: Option<ErrorDetail>,
    pub secret_keys: Option<Vec<MaskedSecretKey>>,
    pub config_data: Option<BTreeMap<String, String>>,
    pub metrics_note: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HelmReleaseSummary {
    pub name: String,
    pub namespace: String,
    pub revision: i32,
    pub status: String,
    pub chart_name: String,
    pub chart_version: String,
    pub app_version: String,
    pub updated_at: Option<String>,
    pub description: String,
    pub notes: Option<String>,
    pub values_json: Option<String>,
    pub manifest_yaml: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HelmListResult {
    pub releases: Vec<HelmReleaseSummary>,
    pub decode_warnings: Vec<String>,
    pub mode_label: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HelmResourceDiff {
    pub kind: String,
    pub namespace: Option<String>,
    pub name: String,
    pub change_type: String,
    pub diff_lines: Vec<SemanticDiffLine>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HelmRevisionDiff {
    pub release_name: String,
    pub namespace: String,
    pub from_revision: i32,
    pub to_revision: i32,
    pub from_chart_version: String,
    pub to_chart_version: String,
    pub from_app_version: String,
    pub to_app_version: String,
    pub values_diff: Vec<SemanticDiffLine>,
    pub resource_diffs: Vec<HelmResourceDiff>,
    pub secrets_redacted_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "camelCase")]
pub enum RbacVerdict {
    Allowed,
    Denied { reason: String },
    Unknown { error: String },
}

impl RbacVerdict {
    pub fn is_allowed(&self) -> bool {
        matches!(self, Self::Allowed)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RbacCheckRequest {
    pub context_id: ContextId,
    pub namespace: Option<String>,
    pub verb: String,
    pub group: String,
    pub resource: String,
    pub subresource: Option<String>,
    pub name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RbacCheckResult {
    pub request: RbacCheckRequest,
    pub verdict: RbacVerdict,
    pub checked_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WriteModeState {
    pub context_id: ContextId,
    pub enabled: bool,
    pub enabled_at: Option<DateTime<Utc>>,
    pub expires_at: Option<DateTime<Utc>>,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MutationKind {
    Scale,
    Restart,
    Delete,
    ApplyYaml,
    CreateYaml,
    PatchConfigMap,
    RolloutUndo,
    SuspendCronJob,
    ResumeCronJob,
}

impl MutationKind {
    pub fn k8s_verb(self) -> &'static str {
        match self {
            Self::CreateYaml => "create",
            Self::Delete => "delete",
            Self::ApplyYaml
            | Self::Scale
            | Self::Restart
            | Self::PatchConfigMap
            | Self::RolloutUndo
            | Self::SuspendCronJob
            | Self::ResumeCronJob => "patch",
        }
    }

    pub fn requires_typed_confirmation(self, kind: &str, target_replicas: Option<i32>) -> bool {
        match self {
            Self::Delete => true,
            Self::Scale => target_replicas.is_some_and(|r| r <= 0),
            _ => matches!(kind, "Namespace" | "CustomResourceDefinition"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DiffLineKind {
    Context,
    Added,
    Removed,
    Modified,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SemanticDiffLine {
    pub kind: DiffLineKind,
    pub path: String,
    pub old_value: Option<String>,
    pub new_value: Option<String>,
    pub display: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MutationRequest {
    pub context_id: ContextId,
    pub target: ResourceRef,
    pub mutation_kind: MutationKind,
    pub desired_replicas: Option<i32>,
    pub yaml_content: Option<String>,
    pub config_map_data: Option<BTreeMap<String, String>>,
    pub target_revision: Option<i64>,
    #[serde(default)]
    pub preview_id: Option<String>,
    #[serde(default)]
    pub ai_attribution: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActionPreview {
    pub preview_id: String,
    pub context_id: ContextId,
    pub target: ResourceRef,
    pub mutation_kind: MutationKind,
    pub summary: String,
    pub impact_lines: Vec<String>,
    pub diff_lines: Vec<SemanticDiffLine>,
    #[serde(default)]
    pub security_warnings: Vec<String>,
    pub dry_run_passed: bool,
    pub dry_run_message: String,
    pub rbac_verdict: RbacVerdict,
    pub write_mode_active: bool,
    pub is_noop: bool,
    pub requires_typed_confirmation: bool,
    pub blocked_reason: Option<String>,
    pub can_execute: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActionExecutionResult {
    pub activity_id: String,
    #[serde(default)]
    pub correlation_id: String,
    pub succeeded: bool,
    pub message: String,
    pub error: Option<ErrorDetail>,
    pub updated_resource_version: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivityEntry {
    pub id: String,
    pub timestamp: DateTime<Utc>,
    pub context_id: String,
    pub namespace: Option<String>,
    pub kind: String,
    pub name: String,
    pub action: String,
    pub summary: String,
    pub outcome: String,
    pub error_message: Option<String>,
    pub correlation_id: String,
    /// Only for AI requests, and missing for those recorded by older versions.
    #[serde(default)]
    pub ai: Option<AiRequestDetails>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum EdgeKind {
    OwnerRef,
    ScheduledOn,
    ServiceSelector,
    IngressBackend,
    ConfigRef,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GraphNode {
    pub uid: String,
    #[serde(default)]
    pub api_version: String,
    pub kind: String,
    #[serde(default)]
    pub plural: String,
    pub name: String,
    pub namespace: Option<String>,
    pub health: HealthStatus,
    pub status_label: String,
    pub x: f32,
    pub y: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TypedEdge {
    pub id: String,
    pub source_uid: String,
    pub target_uid: String,
    pub source_label: String,
    pub target_label: String,
    pub source_kind: String,
    pub target_kind: String,
    pub edge_kind: EdgeKind,
    pub provenance_field: String,
    pub provenance_detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DependencyGraph {
    pub context_id: ContextId,
    pub scope: NamespaceScope,
    pub nodes: Vec<GraphNode>,
    pub edges: Vec<TypedEdge>,
    pub layout_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum FindingCategory {
    Incident,
    /// A Warning event about a problem that is over. Kubernetes keeps events for about an hour.
    Past,
    Hygiene,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum FindingSeverity {
    Critical,
    Warning,
    Info,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FindingEvidence {
    pub source: String,
    pub field: String,
    pub message: String,
    pub observed_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IncidentFinding {
    pub id: String,
    pub category: FindingCategory,
    pub severity: FindingSeverity,
    pub title: String,
    pub summary: String,
    pub target: ResourceRef,
    pub evidence: Vec<FindingEvidence>,
    pub guidance: String,
    pub is_heuristic_advice: bool,
    pub first_seen: Option<String>,
    pub last_seen: Option<String>,
    pub occurrence_count: u32,
}

/// Findings from the resources that could be read, and the ones that could not.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IncidentReport {
    pub findings: Vec<IncidentFinding>,
    pub unread: Vec<UnreadSource>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UnreadSource {
    pub resource: String,
    pub error: ErrorDetail,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectDefinition {
    pub id: String,
    pub name: String,
    pub description: String,
    pub context_ids: Vec<String>,
    pub namespaces: Vec<String>,
    pub label_selector: Option<String>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LogLine {
    pub seq: u64,
    pub timestamp: Option<String>,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LogBatch {
    pub stream_id: String,
    pub context_id: ContextId,
    pub generation: Generation,
    pub pod_name: String,
    pub container_name: String,
    pub lines: Vec<LogLine>,
    pub dropped_count: u64,
    pub ended: bool,
    pub error: Option<ErrorDetail>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PortForwardInfo {
    pub id: String,
    pub context_id: ContextId,
    pub namespace: String,
    pub pod_name: String,
    pub remote_port: u16,
    pub local_port: u16,
    pub bind_address: String,
    pub active: bool,
    pub started_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchResultItem {
    pub id: String,
    pub category: String,
    pub kind: String,
    pub title: String,
    pub subtitle: String,
    pub context_id: Option<ContextId>,
    pub namespace: Option<String>,
    pub resource_ref: Option<ResourceRef>,
    pub route: Option<String>,
    pub requires_write: bool,
    pub score: i32,
}

fn default_zoom_percent() -> u32 {
    100
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserPreferences {
    pub theme: String,
    pub density: String,
    pub write_mode_timeout_minutes: u32,
    pub reduced_motion: bool,
    pub auto_refresh_seconds: u32,
    #[serde(default = "default_zoom_percent")]
    pub zoom_percent: u32,
    pub extra_kubeconfig_paths: Vec<String>,
}

impl Default for UserPreferences {
    fn default() -> Self {
        Self {
            theme: "system".to_string(),
            density: "comfortable".to_string(),
            write_mode_timeout_minutes: 15,
            reduced_motion: false,
            auto_refresh_seconds: 30,
            zoom_percent: 100,
            extra_kubeconfig_paths: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HygieneRuleSummary {
    pub rule_key: String,
    pub title: String,
    pub count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HomeOverview {
    pub context_id: ContextId,
    pub context_name: String,
    #[serde(default)]
    pub generation: Generation,
    pub is_demo: bool,
    pub kubernetes_version: Option<String>,
    pub connection_state: RequestState,
    pub last_contact_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub error: Option<ErrorDetail>,
    pub nodes_state: RequestState,
    pub nodes_total: Option<usize>,
    pub nodes_ready: Option<usize>,
    pub pods_state: RequestState,
    pub pods_total: Option<usize>,
    pub pods_running: Option<usize>,
    #[serde(default)]
    pub pods_succeeded: Option<usize>,
    pub pods_failing: Option<usize>,
    pub pods_pending: Option<usize>,
    pub workloads_state: RequestState,
    pub workloads_total: Option<usize>,
    pub workloads_degraded: Option<usize>,
    #[serde(default)]
    pub primary_workloads_total: Option<usize>,
    #[serde(default)]
    pub statefulsets_total: Option<usize>,
    #[serde(default)]
    pub daemonsets_total: Option<usize>,
    #[serde(default)]
    pub cronjobs_total: Option<usize>,
    pub events_state: RequestState,
    pub warning_events: Vec<EventSummary>,
    pub recent_activity: Vec<ActivityEntry>,
    #[serde(default)]
    pub top_incidents: Vec<IncidentFinding>,
    /// Resources that the incident check needs but could not read.
    pub incidents_unread: Vec<String>,
    #[serde(default)]
    pub top_hygiene_rules: Vec<HygieneRuleSummary>,
    pub incident_count: Option<usize>,
    pub hygiene_count: Option<usize>,
    /// `None` if the nodes could not be read.
    pub gpus: Option<GpuTotals>,
}

/// The app could not open its database, so this session keeps everything in memory only.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageProblem {
    pub reason: String,
    pub database_path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagnosticsReport {
    pub app_name: String,
    pub app_version: String,
    pub os_info: String,
    pub kubectl_dependency_required: bool,
    pub kubeconfig_sources: Vec<String>,
    pub active_contexts: usize,
    pub log_dir: String,
    pub data_dir: String,
    pub recent_logs: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ai_summary: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_state_truthfulness_rules() {
        assert!(!RequestState::Idle.allows_numeric_count());
        assert!(!RequestState::Loading.allows_numeric_count());
        assert!(!RequestState::Offline.allows_numeric_count());
        assert!(!RequestState::Unauthorized.allows_numeric_count());
        assert!(!RequestState::NotFound.allows_numeric_count());
        assert!(!RequestState::Error.allows_numeric_count());
        assert!(RequestState::Live.allows_numeric_count());
        assert!(RequestState::Refreshing.allows_numeric_count());
        assert!(RequestState::Stale.allows_numeric_count());
        assert!(!RequestState::Stale.allows_writes());
        assert!(!RequestState::Offline.allows_writes());
        assert!(RequestState::Live.allows_writes());
    }

    #[test]
    fn namespace_scope_matching() {
        let all = NamespaceScope::AllNamespaces;
        assert!(all.matches_namespace(Some("monitoring")));
        assert!(all.matches_namespace(None));

        let single = NamespaceScope::Single {
            namespace: "monitoring".into(),
        };
        assert!(single.matches_namespace(Some("monitoring")));
        assert!(!single.matches_namespace(Some("ai-gateway")));
        assert!(single.matches_namespace(None));

        let cluster = NamespaceScope::ClusterScoped;
        assert!(cluster.matches_namespace(None));
        assert!(!cluster.matches_namespace(Some("default")));
    }

    #[test]
    fn request_state_wire_serialization_is_snake_case() {
        let json = serde_json::to_string(&RequestState::NotFound).unwrap();
        assert_eq!(json, "\"not_found\"");
        let parsed: RequestState = serde_json::from_str("\"unauthorized\"").unwrap();
        assert_eq!(parsed, RequestState::Unauthorized);
    }
}
