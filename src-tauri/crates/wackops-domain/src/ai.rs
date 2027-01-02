use crate::{
    ContextId, ErrorDetail, Generation, GpuClusterUse, GpuLive, GpuNode, GpuPodDetails,
    HelmRevisionDiff, HomeOverview, IncidentFinding, LogLine, NamespaceScope, RequestState,
    ResourceRef, TypedEdge,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// A name or address that the AI only sees as a placeholder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HiddenName {
    pub placeholder: String,
    pub value: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RedactionStats {
    pub secrets_blocked: usize,
    pub env_values: usize,
    pub jwts: usize,
    pub vendor_keys: usize,
    pub pem_blocks: usize,
    pub url_creds: usize,
    pub headers: usize,
    pub high_entropy: usize,
    pub ips_hosts_pii: usize,
    pub stripped_k8s_fields: usize,
}

impl RedactionStats {
    pub fn total(&self) -> usize {
        self.secrets_blocked
            + self.env_values
            + self.jwts
            + self.vendor_keys
            + self.pem_blocks
            + self.url_creds
            + self.headers
            + self.high_entropy
            + self.ips_hosts_pii
            + self.stripped_k8s_fields
    }

    pub fn merge(&mut self, other: &Self) {
        self.secrets_blocked += other.secrets_blocked;
        self.env_values += other.env_values;
        self.jwts += other.jwts;
        self.vendor_keys += other.vendor_keys;
        self.pem_blocks += other.pem_blocks;
        self.url_creds += other.url_creds;
        self.headers += other.headers;
        self.high_entropy += other.high_entropy;
        self.ips_hosts_pii += other.ips_hosts_pii;
        self.stripped_k8s_fields += other.stripped_k8s_fields;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AiProviderPreset {
    OpenAi,
    Ollama,
    LiteLlm,
    Vllm,
    OpenRouter,
    Custom,
}

impl AiProviderPreset {
    pub fn label(self) -> &'static str {
        match self {
            Self::OpenAi => "OpenAI",
            Self::Ollama => "Ollama",
            Self::LiteLlm => "LiteLLM",
            Self::Vllm => "vLLM / llama.cpp",
            Self::OpenRouter => "OpenRouter",
            Self::Custom => "Custom OpenAI-Compatible",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "camelCase")]
pub enum AiAuthMode {
    Bearer,
    ApiKeyHeader {
        #[serde(rename = "headerName")]
        header_name: String,
    },
    None,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "camelCase")]
pub enum AiProxyMode {
    System,
    Direct,
    Custom { url: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AiEndpointClass {
    Loopback,
    PrivateNetwork,
    PublicCloud,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AiContextEgressPolicy {
    Allow,
    Ask,
    Block,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AiStructuredOutputMode {
    Auto,
    JsonSchema,
    JsonObject,
    PromptOnly,
}

fn default_true() -> bool {
    true
}

fn default_max_context_tokens() -> u32 {
    8192
}

fn default_log_tail_lines() -> u32 {
    80
}

fn default_max_events() -> u32 {
    20
}

fn default_context_policy() -> AiContextEgressPolicy {
    AiContextEgressPolicy::Ask
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AiSettings {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub default_profile_id: Option<String>,
    #[serde(default = "default_true")]
    pub include_events_by_default: bool,
    #[serde(default = "default_true")]
    pub include_logs_by_default: bool,
    #[serde(default = "default_true")]
    pub include_yaml_by_default: bool,
    #[serde(default = "default_true")]
    pub include_topology_by_default: bool,
    #[serde(default = "default_max_context_tokens")]
    pub max_context_tokens: u32,
    #[serde(default = "default_log_tail_lines")]
    pub default_log_tail_lines: u32,
    #[serde(default = "default_max_events")]
    pub default_max_events: u32,
    #[serde(default = "default_context_policy")]
    pub default_context_policy: AiContextEgressPolicy,
    #[serde(default = "default_true")]
    pub scrub_network_and_pii: bool,
    #[serde(default)]
    pub extra_redacted_prefixes: Vec<String>,
}

impl Default for AiSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            default_profile_id: None,
            include_events_by_default: true,
            include_logs_by_default: true,
            include_yaml_by_default: true,
            include_topology_by_default: true,
            max_context_tokens: default_max_context_tokens(),
            default_log_tail_lines: default_log_tail_lines(),
            default_max_events: default_max_events(),
            default_context_policy: default_context_policy(),
            scrub_network_and_pii: true,
            extra_redacted_prefixes: Vec::new(),
        }
    }
}

fn default_first_byte_timeout_secs() -> u64 {
    30
}

/// Reasoning models spend part of this before they start to answer.
pub const DEFAULT_MAX_OUTPUT_TOKENS: u32 = 4096;

fn default_max_output_tokens() -> u32 {
    DEFAULT_MAX_OUTPUT_TOKENS
}

fn default_temperature() -> f32 {
    0.15
}

fn default_structured_mode() -> AiStructuredOutputMode {
    AiStructuredOutputMode::Auto
}

fn default_proxy_mode() -> AiProxyMode {
    AiProxyMode::System
}

/// Non-secret AI provider profile metadata.
/// Raw API keys are NEVER stored in SQLite or serialized over IPC.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AiProviderProfile {
    pub id: String,
    pub name: String,
    pub preset: AiProviderPreset,
    pub base_url: String,
    pub endpoint_class: AiEndpointClass,
    pub model: String,
    pub auth_mode: AiAuthMode,
    #[serde(default = "default_proxy_mode")]
    pub proxy_mode: AiProxyMode,
    #[serde(default = "default_structured_mode")]
    pub structured_output_mode: AiStructuredOutputMode,
    #[serde(default)]
    pub ca_cert_path: Option<String>,
    #[serde(default)]
    pub allow_insecure_lan_http: bool,
    #[serde(default = "default_first_byte_timeout_secs")]
    pub first_byte_timeout_secs: u64,
    #[serde(default = "default_max_output_tokens")]
    pub max_output_tokens: u32,
    #[serde(default = "default_temperature")]
    pub temperature: f32,
    #[serde(default)]
    pub is_default: bool,
    #[serde(default)]
    pub has_api_key: bool,
    #[serde(default)]
    pub key_last4: Option<String>,
    #[serde(default)]
    pub key_updated_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Input payload for creating or updating a provider profile (excluding secret API key).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AiProviderProfileInput {
    #[serde(default)]
    pub id: Option<String>,
    pub name: String,
    pub preset: AiProviderPreset,
    pub base_url: String,
    pub model: String,
    pub auth_mode: AiAuthMode,
    #[serde(default = "default_proxy_mode")]
    pub proxy_mode: AiProxyMode,
    #[serde(default = "default_structured_mode")]
    pub structured_output_mode: AiStructuredOutputMode,
    #[serde(default)]
    pub ca_cert_path: Option<String>,
    #[serde(default)]
    pub allow_insecure_lan_http: bool,
    #[serde(default = "default_first_byte_timeout_secs")]
    pub first_byte_timeout_secs: u64,
    #[serde(default = "default_max_output_tokens")]
    pub max_output_tokens: u32,
    #[serde(default = "default_temperature")]
    pub temperature: f32,
    #[serde(default)]
    pub is_default: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AiContextPolicyEntry {
    pub context_id: ContextId,
    pub policy: AiContextEgressPolicy,
    #[serde(default)]
    pub scrub_network_and_pii_override: Option<bool>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AiModelInfo {
    pub id: String,
    #[serde(default)]
    pub owned_by: Option<String>,
    #[serde(default)]
    pub context_window: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AiModelsResult {
    pub state: RequestState,
    pub models: Vec<AiModelInfo>,
    pub manual_override_recommended: bool,
    #[serde(default)]
    pub note: Option<String>,
    #[serde(default)]
    pub error: Option<ErrorDetail>,
    pub duration_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AiConnectionTestResult {
    pub state: RequestState,
    pub endpoint_class: AiEndpointClass,
    pub normalized_base_url: String,
    pub resolved_host: String,
    pub model_checked: String,
    pub models_endpoint_supported: bool,
    pub chat_probe_ok: bool,
    pub latency_ms: u64,
    pub message: String,
    #[serde(default)]
    pub error: Option<ErrorDetail>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AiTaskKind {
    AskQuestion,
    DiagnoseIncident,
    AnalyzeLogs,
    ExplainResource,
    DiagnoseRbac,
    AnalyzeBlastRadius,
    AnalyzeHelmDiff,
    CheckCluster,
}

impl AiTaskKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::AskQuestion => "Question",
            Self::DiagnoseIncident => "Incident Diagnosis",
            Self::AnalyzeLogs => "Pod Log Triage",
            Self::ExplainResource => "YAML / Resource Explanation",
            Self::DiagnoseRbac => "RBAC Denial Diagnosis",
            Self::AnalyzeBlastRadius => "Blast-Radius Analysis",
            Self::AnalyzeHelmDiff => "Helm Upgrade Risk Analysis",
            Self::CheckCluster => "Cluster Check-up",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum AiAttachmentSpec {
    ResourceSummary {
        target: ResourceRef,
    },
    ResourceYaml {
        target: ResourceRef,
    },
    ResourceEvents {
        target: ResourceRef,
        #[serde(default, rename = "maxEvents")]
        max_events: Option<u32>,
    },
    PodLogs {
        namespace: String,
        #[serde(rename = "podName")]
        pod_name: String,
        #[serde(default)]
        container: Option<String>,
        #[serde(default)]
        previous: bool,
        lines: Vec<LogLine>,
    },
    Incidents {
        findings: Vec<IncidentFinding>,
    },
    RbacDenial {
        verb: String,
        group: String,
        resource: String,
        #[serde(default)]
        subresource: Option<String>,
        #[serde(default)]
        namespace: Option<String>,
        #[serde(default)]
        name: Option<String>,
        reason: String,
    },
    TopologyNeighborhood {
        focus: ResourceRef,
        upstream: Vec<TypedEdge>,
        downstream: Vec<TypedEdge>,
        #[serde(default, rename = "neighborSummaries")]
        neighbor_summaries: Vec<String>,
    },
    HelmDiff {
        namespace: String,
        #[serde(rename = "releaseName")]
        release_name: String,
        #[serde(rename = "fromRevision")]
        from_revision: i32,
        #[serde(rename = "toRevision")]
        to_revision: i32,
        diff: HelmRevisionDiff,
    },
    /// Who can do what in a namespace.
    NamespaceAccess {
        namespace: String,
    },
    /// Counts of nodes, Pods, workloads and GPUs.
    ClusterOverview {
        scope: NamespaceScope,
        overview: Box<HomeOverview>,
    },
    /// What the details of a Pod or Node say about GPUs.
    Gpu {
        pod: Option<Box<GpuPodDetails>>,
        /// The node of the Pod, or all that have GPUs if the Pod waits for one.
        nodes: Vec<GpuNode>,
        /// Only for a Pod that waits for a GPU.
        cluster: Option<GpuClusterUse>,
        /// `None` if it does not apply or could not be read.
        live: Option<GpuLive>,
    },
    /// Earlier questions and answers that the request follows up on, oldest first.
    Conversation {
        turns: Vec<AiConversationTurn>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AiConversationTurn {
    pub question: String,
    pub answer: String,
    /// What the placeholders in the answer stand for, and those of all answers before it.
    #[serde(default)]
    pub hidden_names: Vec<HiddenName>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrepareAiPromptRequest {
    pub context_id: ContextId,
    pub generation: Generation,
    pub task_kind: AiTaskKind,
    #[serde(default)]
    pub profile_id: Option<String>,
    pub user_prompt: String,
    #[serde(default)]
    pub attachments: Vec<AiAttachmentSpec>,
    #[serde(default)]
    pub disabled_attachment_ids: Vec<String>,
    #[serde(default)]
    pub scrub_network_and_pii: Option<bool>,
    /// Instead of the one in the settings.
    #[serde(default)]
    pub max_context_tokens: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreparedAttachmentPreview {
    pub id: String,
    pub label: String,
    pub kind: String,
    pub priority: u8,
    pub bytes: usize,
    pub estimated_tokens: u32,
    pub included: bool,
    /// There was no room for it.
    pub left_out: bool,
    pub truncated: bool,
    pub redacted_preview: String,
    pub redaction_stats: RedactionStats,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreparedPromptManifest {
    pub manifest_id: String,
    pub context_id: ContextId,
    pub context_name: String,
    pub generation: Generation,
    pub task_kind: AiTaskKind,
    pub profile_id: String,
    pub profile_name: String,
    pub model: String,
    pub endpoint_host: String,
    pub endpoint_class: AiEndpointClass,
    pub allow_insecure_lan_http: bool,
    pub egress_policy: AiContextEgressPolicy,
    pub is_production_context: bool,
    pub scrub_network_and_pii: bool,
    /// For the user's own screen. They are not part of what is sent.
    pub hidden_names: Vec<HiddenName>,
    pub user_prompt_redacted: String,
    pub question_shortened: bool,
    pub attachments: Vec<PreparedAttachmentPreview>,
    pub total_bytes: usize,
    pub estimated_tokens: u32,
    pub max_context_tokens: u32,
    /// If evidence was shortened: the limit that takes all of it, or as much as possible.
    pub roomier_limit: Option<u32>,
    pub redaction_stats: RedactionStats,
    pub warnings: Vec<String>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AiCitation {
    pub tag: String,
    pub kind: String,
    pub target_label: String,
    #[serde(default)]
    pub log_seq: Option<u64>,
    #[serde(default)]
    pub yaml_path: Option<String>,
    #[serde(default)]
    pub event_reason: Option<String>,
    #[serde(default)]
    pub resource_kind: Option<String>,
    #[serde(default)]
    pub resource_name: Option<String>,
    #[serde(default)]
    pub resource_namespace: Option<String>,
    pub verified: bool,
}

/// Strictly bounded draft remediation proposals.
/// Explicitly contains NO `Delete` variant and can NEVER execute without human approval
/// through `MutationPreviewDialog` or `TerminalPane` (`confirmedExec = false`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum AiDraftRemediation {
    Scale {
        title: String,
        rationale: String,
        target: ResourceRef,
        #[serde(rename = "desiredReplicas")]
        desired_replicas: i32,
    },
    Restart {
        title: String,
        rationale: String,
        target: ResourceRef,
    },
    PatchConfigMap {
        title: String,
        rationale: String,
        target: ResourceRef,
        #[serde(rename = "configMapData")]
        config_map_data: BTreeMap<String, String>,
    },
    ApplyYamlPatch {
        title: String,
        rationale: String,
        target: ResourceRef,
        #[serde(rename = "yamlContent")]
        yaml_content: String,
    },
    CreateYaml {
        title: String,
        rationale: String,
        target: ResourceRef,
        #[serde(rename = "yamlContent")]
        yaml_content: String,
    },
    DiagnosticExec {
        title: String,
        rationale: String,
        namespace: String,
        #[serde(rename = "podName")]
        pod_name: String,
        #[serde(default)]
        container: Option<String>,
        command: Vec<String>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AiAnalysisStructuredResult {
    pub summary: String,
    #[serde(default)]
    pub root_cause_hypotheses: Vec<String>,
    #[serde(default)]
    pub recommended_checks: Vec<String>,
    #[serde(default)]
    pub citations: Vec<AiCitation>,
    #[serde(default)]
    pub drafts: Vec<AiDraftRemediation>,
    /// Questions that the AI suggests to ask next.
    #[serde(default)]
    pub follow_ups: Vec<String>,
    pub raw_markdown: String,
    pub structured_mode_used: String,
}

/// How an AI answer ended. Everything but `Finished` means that it is incomplete.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AiAnswerEnd {
    Finished,
    TokenLimit,
    ContentFilter,
    /// The server gave up, or the connection closed before it said that the answer was done.
    Interrupted,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AiTokenUsage {
    #[serde(default)]
    pub prompt_tokens: Option<u32>,
    #[serde(default)]
    pub completion_tokens: Option<u32>,
    #[serde(default)]
    pub total_tokens: Option<u32>,
}

/// What Session Activity keeps about an AI request. Never the prompt, the attached data or the
/// answer (ADR 0003).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AiRequestDetails {
    /// Kind and name of the resource the request was about
    pub target: Option<String>,
    pub profile_name: String,
    pub model: String,
    pub endpoint_class: AiEndpointClass,
    pub egress_policy: AiContextEgressPolicy,
    pub pseudonymized: bool,
    pub attachment_kinds: Vec<String>,
    pub context_bytes: usize,
    pub redactions: usize,
    pub duration_ms: u64,
    /// `None` if the request was cancelled or failed before the answer ended
    pub end: Option<AiAnswerEnd>,
    pub usage: Option<AiTokenUsage>,
    pub citations: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum AiStreamPayload {
    Started {
        model: String,
        #[serde(rename = "endpointHost")]
        endpoint_host: String,
        #[serde(rename = "endpointClass")]
        endpoint_class: AiEndpointClass,
    },
    Delta {
        text: String,
    },
    Completed {
        result: AiAnalysisStructuredResult,
        #[serde(default)]
        usage: Option<AiTokenUsage>,
        #[serde(rename = "durationMs")]
        duration_ms: u64,
        end: AiAnswerEnd,
    },
    Cancelled {
        #[serde(rename = "partialText")]
        partial_text: String,
        reason: String,
    },
    Error {
        state: RequestState,
        error: ErrorDetail,
        #[serde(rename = "partialText")]
        partial_text: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AiStreamEnvelope {
    pub stream_id: String,
    pub manifest_id: String,
    pub context_id: ContextId,
    pub generation: Generation,
    pub seq: u64,
    pub payload: AiStreamPayload,
}
