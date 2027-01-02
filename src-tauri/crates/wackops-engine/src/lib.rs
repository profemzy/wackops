mod access;
mod ai_gpu;
pub mod ai_orchestrator;
mod blast;
pub mod demo;
mod demo_workloads;
#[cfg(test)]
mod dra_tests;
mod gpu;
mod gpu_live;
pub mod search;

use crate::ai_orchestrator::StagedManifestRecord;
use crate::demo::{DEMO_CTX_PRIMARY, DEMO_CTX_RESTRICTED, DemoCluster, is_suspended};
use chrono::{Duration as ChronoDuration, Utc};
use k8s_openapi::api::core::v1::Pod;
use kube::Client;
use kube::api::{Api, AttachParams};
use kube::config::Kubeconfig;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::AsyncReadExt;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::RwLock;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use wackops_ai::client::OpenAiCompatProvider;
use wackops_ai::credentials::{InMemorySecretStore, SecretStore, default_secret_store};
use wackops_diagnostics::{AppPaths, DiagnosticsStore};
use wackops_domain::{
    ActionExecutionResult, ActionPreview, ActivityEntry, ApiResourceDescriptor, ContextId,
    ContextInfo, DependencyGraph, DiagnosticsReport, DiffLineKind, ErrorDetail, EventSummary,
    FindingCategory, Generation, HelmListResult, HelmReleaseSummary, HelmRevisionDiff,
    HomeOverview, IncidentFinding, IncidentReport, LogBatch, LogLine, MutationKind,
    MutationRequest, NamespaceScope, PortForwardInfo, ProjectDefinition, RbacCheckRequest,
    RbacCheckResult, RbacVerdict, RequestState, ResourceDetail, ResourceRef, ResourceSummary,
    ScopedResponse, SearchResultItem, SemanticDiffLine, StorageProblem, UnreadSource,
    UserPreferences, WriteModeState,
};
use wackops_graph::{
    PodsRead, add_gpu_incidents, analyze_incidents, build_dependency_graph, gpu_summary, uses_gpu,
};
use wackops_kube::KubeError;
use wackops_kube::client::{
    check_rbac, diff_json_values, discover_api_resources, execute_mutation,
    fetch_kubernetes_version, fetch_pod_logs_once, get_resource_detail, lint_k8s_security_risks,
    list_dynamic_resources, list_events, list_helm_release_revisions, list_helm_releases,
    list_namespaces, merge_partial, open_pod_log_stream, parse_single_yaml_document,
    partial_change, preview_mutation, read_next_log_line, refuse_placeholders, reveal_secret_key,
    standard_descriptors, validate_manifest_target_identity,
};
use wackops_kube::gitops::build_git_patch;
use wackops_kube::helm::diff_helm_revisions;
use wackops_kube::kubeconfig::{
    ClientUse, LoadedKubeconfigs, build_client_for_context, load_kubeconfigs,
};
use wackops_storage::AppStorage;

struct ContextRuntime {
    info: ContextInfo,
    /// Every client of this context is built from this, so they all reach the same cluster.
    kubeconfig: Arc<Kubeconfig>,
    client: Option<Client>,
    write_client: Option<Client>,
    stream_client: Option<Client>,
    descriptors: Vec<ApiResourceDescriptor>,
    descriptors_discovered: bool,
    namespaces: Vec<String>,
    cached_resources: HashMap<String, Vec<ResourceSummary>>,
    cached_events: Vec<EventSummary>,
    last_good_at: Option<chrono::DateTime<Utc>>,
    write_mode: WriteModeState,
}

impl ContextRuntime {
    fn is_connected(&self) -> bool {
        self.client.is_some() || self.write_client.is_some() || self.stream_client.is_some()
    }

    fn client_slot(&mut self, client_use: ClientUse) -> &mut Option<Client> {
        match client_use {
            ClientUse::Requests => &mut self.client,
            ClientUse::Writes => &mut self.write_client,
            ClientUse::Streams => &mut self.stream_client,
        }
    }
}

pub(crate) struct ActiveStream {
    pub(crate) cancel: CancellationToken,
    pub(crate) context_id: ContextId,
}

struct ActivePortForward {
    info: PortForwardInfo,
    cancel: CancellationToken,
}

/// Limit on opening a stream. Once open, it may be silent for any length of time.
const STREAM_OPEN_TIMEOUT: Duration = Duration::from_secs(if cfg!(test) { 2 } else { 15 });
const PREVIEW_TTL: Duration = Duration::from_secs(600);

struct CachedPreviewEntry {
    context_id: ContextId,
    target: ResourceRef,
    namespaced: bool,
    payload_hash: String,
    /// What the preview decided, such as to create an object that did not exist.
    mutation_kind: MutationKind,
    requires_typed_confirmation: bool,
    can_execute: bool,
    change: Option<wackops_graph::Change>,
    keeps_gpus: bool,
    created_at: Instant,
}

pub struct WackOpsEngine {
    app_version: String,
    pub(crate) storage: Arc<AppStorage>,
    storage_problem: Option<StorageProblem>,
    pub(crate) diagnostics: Arc<DiagnosticsStore>,
    kubeconfig_sources: RwLock<Vec<String>>,
    pub(crate) contexts: RwLock<HashMap<ContextId, ContextRuntime>>,
    demo_clusters: RwLock<HashMap<ContextId, DemoCluster>>,
    pub(crate) active_context: RwLock<Option<ContextId>>,
    active_scope: RwLock<NamespaceScope>,
    generation: RwLock<Generation>,
    /// The generation in which the active cluster was chosen.
    cluster_chosen_in: RwLock<Generation>,
    log_streams: RwLock<HashMap<String, ActiveStream>>,
    pub(crate) port_forwards: RwLock<HashMap<String, ActivePortForward>>,
    pending_previews: RwLock<HashMap<String, CachedPreviewEntry>>,
    pub(crate) ai_provider: Arc<OpenAiCompatProvider>,
    pub(crate) ai_secrets: Arc<dyn SecretStore>,
    pub(crate) staged_manifests: RwLock<HashMap<String, StagedManifestRecord>>,
    pub(crate) ai_streams: Arc<RwLock<HashMap<String, ActiveStream>>>,
}

impl WackOpsEngine {
    pub fn new(app_version: impl Into<String>, paths: AppPaths) -> Self {
        Self::new_with_secret_store(app_version, paths, default_secret_store())
    }

    pub fn new_with_secret_store(
        app_version: impl Into<String>,
        paths: AppPaths,
        ai_secrets: Arc<dyn SecretStore>,
    ) -> Self {
        let import_key = |id: &str| {
            ai_secrets
                .import_legacy_secret(id)
                .map_err(|e| e.to_string())
        };
        let opened =
            AppStorage::open_or_import(&paths.data_dir, &paths.legacy_data_dir, &import_key);
        let database = AppStorage::file_to_open(&paths.data_dir, &paths.legacy_data_dir);
        let mut storage_problem = None;
        let diagnostics = DiagnosticsStore::new(paths);
        diagnostics.record(
            "INFO",
            "engine",
            "Initialized WackOps engine (read-only default).",
        );
        let storage = match opened {
            Ok((storage, imported)) => {
                if imported {
                    diagnostics.record(
                        "INFO",
                        "storage",
                        "Copied settings, Projects and Session Activity from Isakoso.",
                    );
                }
                storage
            }
            Err(err) => {
                diagnostics.record(
                    "ERROR",
                    "storage",
                    &format!(
                        "Could not open the database, so nothing is saved in this session: {err}"
                    ),
                );
                storage_problem = Some(StorageProblem {
                    reason: err.to_string(),
                    database_path: database.display().to_string(),
                });
                AppStorage::open_in_memory().expect("in-memory SQLite")
            }
        };
        Self {
            app_version: app_version.into(),
            storage: Arc::new(storage),
            storage_problem,
            diagnostics: Arc::new(diagnostics),
            kubeconfig_sources: RwLock::new(Vec::new()),
            contexts: RwLock::new(HashMap::new()),
            demo_clusters: RwLock::new(HashMap::new()),
            active_context: RwLock::new(None),
            active_scope: RwLock::new(NamespaceScope::AllNamespaces),
            generation: RwLock::new(Generation(1)),
            cluster_chosen_in: RwLock::new(Generation(1)),
            log_streams: RwLock::new(HashMap::new()),
            port_forwards: RwLock::new(HashMap::new()),
            pending_previews: RwLock::new(HashMap::new()),
            ai_provider: Arc::new(OpenAiCompatProvider::new()),
            ai_secrets,
            staged_manifests: RwLock::new(HashMap::new()),
            ai_streams: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    pub fn storage_problem(&self) -> Option<StorageProblem> {
        self.storage_problem.clone()
    }

    pub fn log_warning(&self, component: &str, message: &str) {
        self.diagnostics.record("WARN", component, message);
    }

    pub fn new_for_test() -> Self {
        let tmp = std::env::temp_dir().join(format!("wackops-test-{}", Uuid::new_v4()));
        Self::new_with_secret_store(
            "0.1.0-test",
            AppPaths::from_root(&tmp),
            Arc::new(InMemorySecretStore::new()),
        )
    }

    pub async fn current_generation(&self) -> Generation {
        *self.generation.read().await
    }

    pub async fn bump_generation(&self) -> Generation {
        let mut g = self.generation.write().await;
        *g = g.next();
        *g
    }

    /// Whether the cluster is active and was so since `generation`. The namespace may have changed.
    pub(crate) async fn is_active_since(
        &self,
        context_id: &ContextId,
        generation: Generation,
    ) -> bool {
        self.active_context.read().await.as_ref() == Some(context_id)
            && generation >= *self.cluster_chosen_in.read().await
    }

    /// Loads kubeconfig contexts from KUBECONFIG / ~/.kube/config / extra user paths.
    /// Does NOT silently replace missing/failed kubeconfigs with demo data, and never duplicates demo entries.
    pub async fn reload_kubeconfigs(&self) -> Vec<ContextInfo> {
        let prefs = self.storage.load_preferences().unwrap_or_default();
        self.apply_kubeconfigs(load_kubeconfigs(&prefs.extra_kubeconfig_paths))
            .await;
        self.list_contexts().await
    }

    async fn apply_kubeconfigs(&self, loaded: Result<LoadedKubeconfigs, KubeError>) {
        let demo_ids: std::collections::HashSet<ContextId> =
            self.demo_clusters.read().await.keys().cloned().collect();
        match loaded {
            Ok(loaded) => {
                let kubeconfig = Arc::new(loaded.merged);
                *self.kubeconfig_sources.write().await = loaded
                    .sources
                    .iter()
                    .map(|p| p.display().to_string())
                    .collect();
                let fresh_ids: std::collections::HashSet<ContextId> =
                    loaded.contexts.iter().map(|c| c.id.clone()).collect();
                let mut map = self.contexts.write().await;
                let removed: Vec<ContextId> = map
                    .extract_if(|id, _| !demo_ids.contains(id) && !fresh_ids.contains(id))
                    .map(|(id, _)| id)
                    .collect();
                for ctx in loaded.contexts {
                    let id = ctx.id.clone();
                    if let Some(rt) = map.get_mut(&id) {
                        if !rt.is_connected() {
                            rt.info = ContextInfo {
                                connection_state: rt.info.connection_state,
                                last_error: rt.info.last_error.take(),
                                ..ctx
                            };
                            rt.kubeconfig = kubeconfig.clone();
                        }
                        continue;
                    }
                    let runtime = ContextRuntime {
                        info: ctx,
                        kubeconfig: kubeconfig.clone(),
                        client: None,
                        write_client: None,
                        stream_client: None,
                        descriptors: standard_descriptors(),
                        descriptors_discovered: false,
                        namespaces: Vec::new(),
                        cached_resources: HashMap::new(),
                        cached_events: Vec::new(),
                        last_good_at: None,
                        write_mode: WriteModeState {
                            context_id: id.clone(),
                            enabled: false,
                            enabled_at: None,
                            expires_at: None,
                            reason: None,
                        },
                    };
                    map.insert(id, runtime);
                }
                drop(map);
                for id in &removed {
                    self.release_context(id).await;
                }
                self.diagnostics.record(
                    "INFO",
                    "kubeconfig",
                    &format!("Loaded {} kubeconfig context(s).", fresh_ids.len()),
                );
            }
            Err(e) => {
                self.diagnostics
                    .record("WARN", "kubeconfig", &e.to_string());
            }
        }
    }

    /// Explicitly enables the local opt-in demo sandbox contexts (never enabled silently).
    pub async fn enable_demo_mode(&self) -> Vec<ContextInfo> {
        let mut demos = self.demo_clusters.write().await;
        demos.insert(ContextId::new(DEMO_CTX_PRIMARY), DemoCluster::primary());
        demos.insert(
            ContextId::new(DEMO_CTX_RESTRICTED),
            DemoCluster::restricted(),
        );
        drop(demos);

        let mut map = self.contexts.write().await;
        for (id, demo) in self.demo_clusters.read().await.iter() {
            map.entry(id.clone()).or_insert_with(|| ContextRuntime {
                info: demo.context.clone(),
                kubeconfig: Arc::default(),
                client: None,
                write_client: None,
                stream_client: None,
                descriptors: demo.descriptors.clone(),
                descriptors_discovered: true,
                namespaces: demo.namespaces.clone(),
                cached_resources: HashMap::new(),
                cached_events: demo.events.clone(),
                last_good_at: Some(Utc::now()),
                write_mode: WriteModeState {
                    context_id: id.clone(),
                    enabled: false,
                    enabled_at: None,
                    expires_at: None,
                    reason: None,
                },
            });
        }
        drop(map);
        self.diagnostics.record(
            "INFO",
            "demo",
            "User explicitly enabled local demo sandbox contexts (primary + restricted RBAC).",
        );
        self.list_contexts().await
    }

    pub async fn set_demo_offline(
        &self,
        context_id: &ContextId,
        offline: bool,
    ) -> Result<ContextInfo, String> {
        let mut demos = self.demo_clusters.write().await;
        let demo = demos.get_mut(context_id).ok_or_else(|| {
            "Only demo sandbox contexts support simulated offline toggling.".to_string()
        })?;
        demo.simulated_offline = offline;
        demo.context.connection_state = if offline {
            RequestState::Offline
        } else {
            RequestState::Live
        };
        demo.context.last_error = if offline {
            Some(ErrorDetail::new(
                "SIMULATED_OFFLINE",
                "Simulated API server outage for offline truthfulness testing.",
                None,
                true,
                Some("Restore connectivity and press Retry / Sync.".into()),
            ))
        } else {
            None
        };
        let info = demo.context.clone();
        drop(demos);

        if let Some(rt) = self.contexts.write().await.get_mut(context_id) {
            rt.info = info.clone();
        }
        Ok(info)
    }

    pub async fn list_contexts(&self) -> Vec<ContextInfo> {
        let mut out: Vec<ContextInfo> = self
            .contexts
            .read()
            .await
            .values()
            .map(|r| r.info.clone())
            .collect();
        out.sort_by(|a, b| a.is_demo.cmp(&b.is_demo).then_with(|| a.name.cmp(&b.name)));
        out
    }

    /// Switches active context, increments generation, cancels superseded streams,
    /// and ALWAYS resets Write Mode to read-only on the previous context.
    pub async fn select_context(
        &self,
        context_id: ContextId,
    ) -> (Generation, Option<ContextInfo>, WriteModeState) {
        let prev = self.active_context.read().await.clone();
        if let Some(ref prev_id) = prev
            && prev_id != &context_id
        {
            // Reset write mode on previous context
            if let Some(rt) = self.contexts.write().await.get_mut(prev_id) {
                rt.write_mode.enabled = false;
                rt.write_mode.enabled_at = None;
                rt.write_mode.expires_at = None;
                rt.write_mode.reason = Some("Auto-locked on context switch".into());
            }
            self.release_context(prev_id).await;
        }

        *self.active_context.write().await = Some(context_id.clone());
        *self.active_scope.write().await = NamespaceScope::AllNamespaces;
        let next_gen = self.bump_generation().await;
        *self.cluster_chosen_in.write().await = next_gen;

        let mut map = self.contexts.write().await;
        let info = map.get(&context_id).map(|r| r.info.clone());
        let wm = map
            .get_mut(&context_id)
            .map(|r| {
                r.write_mode.enabled = false;
                r.write_mode.clone()
            })
            .unwrap_or(WriteModeState {
                context_id: context_id.clone(),
                enabled: false,
                enabled_at: None,
                expires_at: None,
                reason: None,
            });
        (next_gen, info, wm)
    }

    pub async fn set_namespace_scope(&self, scope: NamespaceScope) -> Generation {
        *self.active_scope.write().await = scope;
        self.bump_generation().await
    }

    pub async fn set_write_mode(
        &self,
        context_id: ContextId,
        enabled: bool,
        reason: Option<String>,
    ) -> WriteModeState {
        let prefs = self.storage.load_preferences().unwrap_or_default();
        let mut map = self.contexts.write().await;
        let state = if let Some(rt) = map.get_mut(&context_id) {
            let now = Utc::now();
            rt.write_mode.enabled = enabled;
            rt.write_mode.enabled_at = if enabled { Some(now) } else { None };
            rt.write_mode.expires_at = if enabled {
                Some(now + ChronoDuration::minutes(prefs.write_mode_timeout_minutes.max(1) as i64))
            } else {
                None
            };
            rt.write_mode.reason = reason.clone();
            rt.write_mode.clone()
        } else {
            WriteModeState {
                context_id: context_id.clone(),
                enabled: false,
                enabled_at: None,
                expires_at: None,
                reason: Some("Unknown context".into()),
            }
        };
        drop(map);
        self.diagnostics.record(
            "INFO",
            "safety",
            &format!(
                "Context '{}' Write Mode -> {}",
                context_id.as_str(),
                if state.enabled {
                    "ENABLED"
                } else {
                    "READ-ONLY"
                }
            ),
        );
        state
    }

    pub async fn get_write_mode(&self, context_id: &ContextId) -> WriteModeState {
        let mut map = self.contexts.write().await;
        if let Some(rt) = map.get_mut(context_id) {
            if rt.write_mode.enabled
                && let Some(exp) = rt.write_mode.expires_at
                && Utc::now() > exp
            {
                rt.write_mode.enabled = false;
                rt.write_mode.reason = Some("Auto-locked after timeout".into());
            }
            rt.write_mode.clone()
        } else {
            WriteModeState {
                context_id: context_id.clone(),
                enabled: false,
                enabled_at: None,
                expires_at: None,
                reason: None,
            }
        }
    }

    async fn get_or_build_client(&self, context_id: &ContextId) -> Result<Client, KubeError> {
        self.client_for(context_id, ClientUse::Requests).await
    }

    /// For log follow, exec and port-forward. The request client drops connections that go quiet.
    async fn get_or_build_stream_client(
        &self,
        context_id: &ContextId,
    ) -> Result<Client, KubeError> {
        self.client_for(context_id, ClientUse::Streams).await
    }

    async fn client_for(
        &self,
        context_id: &ContextId,
        client_use: ClientUse,
    ) -> Result<Client, KubeError> {
        let name = context_id.as_str();
        let not_loaded = || KubeError::Kubeconfig(format!("Context '{name}' is not loaded"));
        loop {
            let kubeconfig = {
                let mut contexts = self.contexts.write().await;
                let rt = contexts.get_mut(context_id).ok_or_else(not_loaded)?;
                if let Some(client) = rt.client_slot(client_use) {
                    return Ok(client.clone());
                }
                rt.kubeconfig.clone()
            };
            let client = build_client_for_context(&kubeconfig, name, client_use).await?;
            let mut contexts = self.contexts.write().await;
            let rt = contexts.get_mut(context_id).ok_or_else(not_loaded)?;
            // A reload during the build may have moved this context to another cluster.
            if Arc::ptr_eq(&rt.kubeconfig, &kubeconfig) {
                *rt.client_slot(client_use) = Some(client.clone());
                return Ok(client);
            }
        }
    }

    /// Probes cluster connectivity, API version, discovery catalog, and namespaces truthfully.
    pub async fn sync_context(&self, context_id: &ContextId) -> ScopedResponse<ContextInfo> {
        let start = Instant::now();
        let cur_gen = self.current_generation().await;
        let scope = NamespaceScope::ClusterScoped;

        // Check demo cluster first
        if let Some(demo) = self.demo_clusters.read().await.get(context_id).cloned() {
            if demo.simulated_offline {
                let err = ErrorDetail::new(
                    "CLUSTER_OFFLINE",
                    "Cannot reach cluster API server (simulated outage).",
                    None,
                    true,
                    Some("Restore connectivity and press Retry.".into()),
                );
                return ScopedResponse::failure(
                    context_id.clone(),
                    cur_gen,
                    scope,
                    RequestState::Offline,
                    err,
                    None,
                    demo.context.last_contact_at,
                    start.elapsed().as_millis() as u64,
                );
            }
            let mut updated_ctx = demo.context;
            updated_ctx.last_contact_at = Some(Utc::now());
            return ScopedResponse::live(
                context_id.clone(),
                cur_gen,
                scope,
                updated_ctx,
                start.elapsed().as_millis() as u64,
            );
        }

        let client = match self.get_or_build_client(context_id).await {
            Ok(c) => c,
            Err(e) => {
                let state = e.to_request_state();
                let err = e.to_error_detail();
                let last_good = self.record_context_failure(context_id, state, &err).await;
                return ScopedResponse::failure(
                    context_id.clone(),
                    cur_gen,
                    scope,
                    state,
                    err,
                    None,
                    last_good,
                    start.elapsed().as_millis() as u64,
                );
            }
        };

        let version = match fetch_kubernetes_version(&client).await {
            Ok(v) => v,
            Err(e) => {
                let state = e.to_request_state();
                let err = e.to_error_detail();
                let last_good = self.record_context_failure(context_id, state, &err).await;
                self.diagnostics.record(
                    "ERROR",
                    "sync",
                    &format!(
                        "Context '{}' sync failed: {}",
                        context_id.as_str(),
                        err.message
                    ),
                );
                return ScopedResponse::failure(
                    context_id.clone(),
                    cur_gen,
                    scope,
                    state,
                    err,
                    None,
                    last_good,
                    start.elapsed().as_millis() as u64,
                );
            }
        };

        let (descriptors, discovered_ok) = match discover_api_resources(&client).await {
            Ok(d) => (d, true),
            Err(_) => (standard_descriptors(), false),
        };
        let namespaces = list_namespaces(&client).await.unwrap_or_default();

        let now = Utc::now();
        let mut map = self.contexts.write().await;
        let info = if let Some(rt) = map.get_mut(context_id) {
            rt.info.kubernetes_version = Some(version);
            rt.info.connection_state = RequestState::Live;
            rt.info.last_contact_at = Some(now);
            rt.info.last_error = None;
            rt.descriptors = descriptors;
            rt.descriptors_discovered = discovered_ok;
            if !namespaces.is_empty() {
                rt.namespaces = namespaces;
            }
            rt.last_good_at = Some(now);
            rt.info.clone()
        } else {
            return ScopedResponse::failure(
                context_id.clone(),
                cur_gen,
                scope,
                RequestState::NotFound,
                ErrorDetail::new(
                    "UNKNOWN_CONTEXT",
                    "Context no longer loaded",
                    Some(404),
                    false,
                    None,
                ),
                None,
                None,
                start.elapsed().as_millis() as u64,
            );
        };
        drop(map);
        self.diagnostics.record(
            "INFO",
            "sync",
            &format!(
                "Synced context '{}' ({}) in {}ms",
                context_id.as_str(),
                info.kubernetes_version.as_deref().unwrap_or("unknown"),
                start.elapsed().as_millis()
            ),
        );
        ScopedResponse::live(
            context_id.clone(),
            cur_gen,
            scope,
            info,
            start.elapsed().as_millis() as u64,
        )
    }

    async fn record_context_failure(
        &self,
        context_id: &ContextId,
        state: RequestState,
        err: &ErrorDetail,
    ) -> Option<chrono::DateTime<Utc>> {
        let mut map = self.contexts.write().await;
        if let Some(rt) = map.get_mut(context_id) {
            rt.info.connection_state = state;
            rt.info.last_error = Some(err.clone());
            rt.last_good_at
        } else {
            None
        }
    }

    pub async fn list_namespaces_for_context(
        &self,
        context_id: &ContextId,
        generation: Generation,
    ) -> ScopedResponse<Vec<String>> {
        let start = Instant::now();
        let scope = NamespaceScope::ClusterScoped;
        if let Some(demo) = self.demo_clusters.read().await.get(context_id).cloned() {
            if demo.simulated_offline {
                return ScopedResponse::failure(
                    context_id.clone(),
                    generation,
                    scope,
                    RequestState::Offline,
                    ErrorDetail::new(
                        "CLUSTER_OFFLINE",
                        "Cluster unreachable (simulated).",
                        None,
                        true,
                        None,
                    ),
                    None,
                    demo.context.last_contact_at,
                    start.elapsed().as_millis() as u64,
                );
            }
            return ScopedResponse::live(
                context_id.clone(),
                generation,
                scope,
                demo.namespaces,
                start.elapsed().as_millis() as u64,
            );
        }

        let client = match self.get_or_build_client(context_id).await {
            Ok(c) => c,
            Err(e) => {
                return ScopedResponse::failure(
                    context_id.clone(),
                    generation,
                    scope,
                    e.to_request_state(),
                    e.to_error_detail(),
                    None,
                    None,
                    start.elapsed().as_millis() as u64,
                );
            }
        };

        match list_namespaces(&client).await {
            Ok(ns) => {
                if let Some(rt) = self.contexts.write().await.get_mut(context_id) {
                    rt.namespaces = ns.clone();
                }
                ScopedResponse::live(
                    context_id.clone(),
                    generation,
                    scope,
                    ns,
                    start.elapsed().as_millis() as u64,
                )
            }
            Err(e) => {
                let state = e.to_request_state();
                let err = e.to_error_detail();
                let last_good = self.record_context_failure(context_id, state, &err).await;
                ScopedResponse::failure(
                    context_id.clone(),
                    generation,
                    scope,
                    state,
                    err,
                    None,
                    last_good,
                    start.elapsed().as_millis() as u64,
                )
            }
        }
    }

    pub async fn list_api_resources(
        &self,
        context_id: &ContextId,
        generation: Generation,
    ) -> ScopedResponse<Vec<ApiResourceDescriptor>> {
        let start = Instant::now();
        let scope = NamespaceScope::ClusterScoped;
        if let Some(demo) = self.demo_clusters.read().await.get(context_id).cloned() {
            if demo.simulated_offline {
                return ScopedResponse::failure(
                    context_id.clone(),
                    generation,
                    scope,
                    RequestState::Offline,
                    ErrorDetail::new(
                        "CLUSTER_OFFLINE",
                        "Cluster unreachable (simulated).",
                        None,
                        true,
                        None,
                    ),
                    None,
                    demo.context.last_contact_at,
                    start.elapsed().as_millis() as u64,
                );
            }
            return ScopedResponse::live(
                context_id.clone(),
                generation,
                scope,
                demo.descriptors,
                start.elapsed().as_millis() as u64,
            );
        }

        let cached = self.contexts.read().await.get(context_id).and_then(|r| {
            if r.descriptors_discovered
                && !r.descriptors.is_empty()
                && r.info.connection_state == RequestState::Live
            {
                Some(r.descriptors.clone())
            } else {
                None
            }
        });
        if let Some(descs) = cached {
            return ScopedResponse::live(
                context_id.clone(),
                generation,
                scope,
                descs,
                start.elapsed().as_millis() as u64,
            );
        }

        let client = match self.get_or_build_client(context_id).await {
            Ok(c) => c,
            Err(e) => {
                return ScopedResponse::failure(
                    context_id.clone(),
                    generation,
                    scope,
                    e.to_request_state(),
                    e.to_error_detail(),
                    None,
                    None,
                    start.elapsed().as_millis() as u64,
                );
            }
        };

        match discover_api_resources(&client).await {
            Ok(descs) => {
                if let Some(rt) = self.contexts.write().await.get_mut(context_id) {
                    rt.descriptors = descs.clone();
                    rt.descriptors_discovered = true;
                }
                ScopedResponse::live(
                    context_id.clone(),
                    generation,
                    scope,
                    descs,
                    start.elapsed().as_millis() as u64,
                )
            }
            Err(e) => {
                let state = e.to_request_state();
                let err = e.to_error_detail();
                let last_good = self.record_context_failure(context_id, state, &err).await;
                ScopedResponse::failure(
                    context_id.clone(),
                    generation,
                    scope,
                    state,
                    err,
                    None,
                    last_good,
                    start.elapsed().as_millis() as u64,
                )
            }
        }
    }

    pub async fn list_resources(
        &self,
        context_id: &ContextId,
        generation: Generation,
        plural: &str,
        api_version: Option<&str>,
        scope: &NamespaceScope,
    ) -> ScopedResponse<Vec<ResourceSummary>> {
        let start = Instant::now();
        // Demo mode
        if let Some(demo) = self.demo_clusters.read().await.get(context_id).cloned() {
            if demo.simulated_offline {
                return ScopedResponse::failure(
                    context_id.clone(),
                    generation,
                    scope.clone(),
                    RequestState::Offline,
                    ErrorDetail::new(
                        "CLUSTER_OFFLINE",
                        "Cannot reach API server (simulated outage). Zero is NOT shown as empty.",
                        None,
                        true,
                        Some("Restore cluster connectivity and click Retry.".into()),
                    ),
                    None,
                    demo.context.last_contact_at,
                    start.elapsed().as_millis() as u64,
                );
            }
            if demo.rbac_restricted && plural == "secrets" {
                return ScopedResponse::failure(
                    context_id.clone(),
                    generation,
                    scope.clone(),
                    RequestState::Unauthorized,
                    ErrorDetail::new(
                        "FORBIDDEN",
                        "RBAC denied: restricted ServiceAccount cannot list secrets in this scope.",
                        Some(403),
                        false,
                        Some("Inspect Access/RBAC to verify Secret read permissions.".into()),
                    ),
                    None,
                    demo.context.last_contact_at,
                    start.elapsed().as_millis() as u64,
                );
            }
            let items: Vec<ResourceSummary> = demo
                .resources
                .into_iter()
                .filter(|r| {
                    r.resource_ref.plural == plural
                        && api_version.is_none_or(|av| r.resource_ref.api_version == av)
                        && scope.matches_namespace(r.resource_ref.namespace.as_deref())
                })
                .collect();
            return ScopedResponse::live(
                context_id.clone(),
                generation,
                scope.clone(),
                items,
                start.elapsed().as_millis() as u64,
            );
        }

        // Resolve descriptor
        let desc = {
            let map = self.contexts.read().await;
            let descs = map
                .get(context_id)
                .map(|r| r.descriptors.clone())
                .unwrap_or_else(standard_descriptors);
            descs
                .into_iter()
                .find(|d| d.plural == plural && api_version.is_none_or(|av| d.api_version == av))
        };
        let desc = match desc {
            Some(d) => d,
            None => {
                return ScopedResponse::failure(
                    context_id.clone(),
                    generation,
                    scope.clone(),
                    RequestState::NotFound,
                    ErrorDetail::new(
                        "UNKNOWN_RESOURCE",
                        format!("Resource '{plural}' is not registered in cluster discovery."),
                        Some(404),
                        false,
                        Some("Run Sync to refresh API discovery.".into()),
                    ),
                    None,
                    None,
                    start.elapsed().as_millis() as u64,
                );
            }
        };

        let client = match self.get_or_build_client(context_id).await {
            Ok(c) => c,
            Err(e) => {
                return ScopedResponse::failure(
                    context_id.clone(),
                    generation,
                    scope.clone(),
                    e.to_request_state(),
                    e.to_error_detail(),
                    None,
                    None,
                    start.elapsed().as_millis() as u64,
                );
            }
        };

        let scope_key = match scope {
            NamespaceScope::AllNamespaces => "*".to_string(),
            NamespaceScope::ClusterScoped => "@cluster".to_string(),
            NamespaceScope::Single { namespace } => format!("ns:{namespace}"),
        };
        let cache_key = format!("{}|{}|{}", desc.api_version, desc.plural, scope_key);
        match list_dynamic_resources(&client, context_id, &desc, scope).await {
            Ok(items) => {
                if let Some(rt) = self.contexts.write().await.get_mut(context_id) {
                    rt.cached_resources.insert(cache_key, items.clone());
                    rt.info.connection_state = RequestState::Live;
                    rt.info.last_contact_at = Some(Utc::now());
                    rt.last_good_at = Some(Utc::now());
                }
                ScopedResponse::live(
                    context_id.clone(),
                    generation,
                    scope.clone(),
                    items,
                    start.elapsed().as_millis() as u64,
                )
            }
            Err(e) => {
                let state = e.to_request_state();
                let err = e.to_error_detail();
                let (stale, last_good) = {
                    let map = self.contexts.read().await;
                    map.get(context_id)
                        .map(|r| (r.cached_resources.get(&cache_key).cloned(), r.last_good_at))
                        .unwrap_or((None, None))
                };
                self.record_context_failure(context_id, state, &err).await;
                let final_state = if state == RequestState::Offline && stale.is_some() {
                    RequestState::Stale
                } else {
                    state
                };
                ScopedResponse::failure(
                    context_id.clone(),
                    generation,
                    scope.clone(),
                    final_state,
                    err,
                    if final_state == RequestState::Stale {
                        stale
                    } else {
                        None
                    },
                    last_good,
                    start.elapsed().as_millis() as u64,
                )
            }
        }
    }

    pub async fn get_detail(
        &self,
        target: &ResourceRef,
        generation: Generation,
    ) -> ScopedResponse<ResourceDetail> {
        let start = Instant::now();
        let scope = match &target.namespace {
            Some(ns) => NamespaceScope::Single {
                namespace: ns.clone(),
            },
            None => NamespaceScope::ClusterScoped,
        };

        if let Some(demo) = self
            .demo_clusters
            .read()
            .await
            .get(&target.context_id)
            .cloned()
        {
            if demo.simulated_offline {
                return ScopedResponse::failure(
                    target.context_id.clone(),
                    generation,
                    scope,
                    RequestState::Offline,
                    ErrorDetail::new(
                        "CLUSTER_OFFLINE",
                        "Cluster unreachable (simulated).",
                        None,
                        true,
                        None,
                    ),
                    None,
                    demo.context.last_contact_at,
                    start.elapsed().as_millis() as u64,
                );
            }
            if demo.rbac_restricted && target.kind == "Secret" {
                return ScopedResponse::failure(
                    target.context_id.clone(),
                    generation,
                    scope,
                    RequestState::Unauthorized,
                    ErrorDetail::new(
                        "FORBIDDEN",
                        "Restricted ServiceAccount cannot read Secrets.",
                        Some(403),
                        false,
                        None,
                    ),
                    None,
                    demo.context.last_contact_at,
                    start.elapsed().as_millis() as u64,
                );
            }
            return match demo.detail_for(target) {
                Some(d) => ScopedResponse::live(
                    target.context_id.clone(),
                    generation,
                    scope,
                    d,
                    start.elapsed().as_millis() as u64,
                ),
                None => ScopedResponse::failure(
                    target.context_id.clone(),
                    generation,
                    scope,
                    RequestState::NotFound,
                    ErrorDetail::new(
                        "NOT_FOUND",
                        "Resource not found in demo cluster.",
                        Some(404),
                        false,
                        None,
                    ),
                    None,
                    None,
                    start.elapsed().as_millis() as u64,
                ),
            };
        }

        let (resolved_target, namespaced) = self.resolve_target_ref(target).await;

        let client = match self.get_or_build_client(&resolved_target.context_id).await {
            Ok(c) => c,
            Err(e) => {
                return ScopedResponse::failure(
                    resolved_target.context_id.clone(),
                    generation,
                    scope,
                    e.to_request_state(),
                    e.to_error_detail(),
                    None,
                    None,
                    start.elapsed().as_millis() as u64,
                );
            }
        };

        match get_resource_detail(&client, &resolved_target, namespaced).await {
            Ok(detail) => ScopedResponse::live(
                resolved_target.context_id.clone(),
                generation,
                scope,
                ResourceDetail {
                    uses_gpu: uses_gpu(&detail.summary)
                        || self.has_devices(&detail.summary.resource_ref).await,
                    ..detail
                },
                start.elapsed().as_millis() as u64,
            ),
            Err(e) => ScopedResponse::failure(
                resolved_target.context_id.clone(),
                generation,
                scope,
                e.to_request_state(),
                e.to_error_detail(),
                None,
                None,
                start.elapsed().as_millis() as u64,
            ),
        }
    }

    pub async fn reveal_secret(
        &self,
        context_id: &ContextId,
        namespace: &str,
        secret_name: &str,
        key: &str,
    ) -> Result<String, ErrorDetail> {
        if let Some(demo) = self.demo_clusters.read().await.get(context_id).cloned() {
            if demo.rbac_restricted {
                return Err(ErrorDetail::new(
                    "FORBIDDEN",
                    "Restricted ServiceAccount cannot reveal Secrets.",
                    Some(403),
                    false,
                    None,
                ));
            }
            return demo
                .secrets
                .get(&(namespace.to_string(), secret_name.to_string()))
                .and_then(|m| m.get(key))
                .cloned()
                .ok_or_else(|| {
                    ErrorDetail::new("NOT_FOUND", "Secret key not found", Some(404), false, None)
                });
        }
        let client = self
            .get_or_build_client(context_id)
            .await
            .map_err(|e| e.to_error_detail())?;
        reveal_secret_key(&client, namespace, secret_name, key)
            .await
            .map_err(|e| e.to_error_detail())
    }

    pub async fn list_events_scoped(
        &self,
        context_id: &ContextId,
        generation: Generation,
        scope: &NamespaceScope,
    ) -> ScopedResponse<Vec<EventSummary>> {
        let start = Instant::now();
        if let Some(demo) = self.demo_clusters.read().await.get(context_id).cloned() {
            if demo.simulated_offline {
                return ScopedResponse::failure(
                    context_id.clone(),
                    generation,
                    scope.clone(),
                    RequestState::Offline,
                    ErrorDetail::new(
                        "CLUSTER_OFFLINE",
                        "Cluster unreachable (simulated).",
                        None,
                        true,
                        None,
                    ),
                    None,
                    demo.context.last_contact_at,
                    start.elapsed().as_millis() as u64,
                );
            }
            let items = demo
                .events
                .into_iter()
                .filter(|e| scope.matches_namespace(e.involved_namespace.as_deref()))
                .collect();
            return ScopedResponse::live(
                context_id.clone(),
                generation,
                scope.clone(),
                items,
                start.elapsed().as_millis() as u64,
            );
        }
        let client = match self.get_or_build_client(context_id).await {
            Ok(c) => c,
            Err(e) => {
                return ScopedResponse::failure(
                    context_id.clone(),
                    generation,
                    scope.clone(),
                    e.to_request_state(),
                    e.to_error_detail(),
                    None,
                    None,
                    start.elapsed().as_millis() as u64,
                );
            }
        };
        match list_events(&client, scope).await {
            Ok(ev) => {
                if let Some(rt) = self.contexts.write().await.get_mut(context_id) {
                    rt.cached_events = ev.clone();
                }
                ScopedResponse::live(
                    context_id.clone(),
                    generation,
                    scope.clone(),
                    ev,
                    start.elapsed().as_millis() as u64,
                )
            }
            Err(e) => ScopedResponse::failure(
                context_id.clone(),
                generation,
                scope.clone(),
                e.to_request_state(),
                e.to_error_detail(),
                None,
                None,
                start.elapsed().as_millis() as u64,
            ),
        }
    }

    pub async fn list_helm_scoped(
        &self,
        context_id: &ContextId,
        generation: Generation,
        scope: &NamespaceScope,
    ) -> ScopedResponse<HelmListResult> {
        let start = Instant::now();
        if let Some(demo) = self.demo_clusters.read().await.get(context_id).cloned() {
            if demo.simulated_offline {
                return ScopedResponse::failure(
                    context_id.clone(),
                    generation,
                    scope.clone(),
                    RequestState::Offline,
                    ErrorDetail::new(
                        "CLUSTER_OFFLINE",
                        "Cluster unreachable (simulated).",
                        None,
                        true,
                        None,
                    ),
                    None,
                    demo.context.last_contact_at,
                    start.elapsed().as_millis() as u64,
                );
            }
            return match demo.helm_list(scope) {
                Ok(res) => ScopedResponse::live(
                    context_id.clone(),
                    generation,
                    scope.clone(),
                    res,
                    start.elapsed().as_millis() as u64,
                ),
                Err(msg) => ScopedResponse::failure(
                    context_id.clone(),
                    generation,
                    scope.clone(),
                    RequestState::Unauthorized,
                    ErrorDetail::new(
                        "FORBIDDEN",
                        msg,
                        Some(403),
                        false,
                        Some("Helm v3 discovery requires Secret list access.".into()),
                    ),
                    None,
                    demo.context.last_contact_at,
                    start.elapsed().as_millis() as u64,
                ),
            };
        }

        let client = match self.get_or_build_client(context_id).await {
            Ok(c) => c,
            Err(e) => {
                return ScopedResponse::failure(
                    context_id.clone(),
                    generation,
                    scope.clone(),
                    e.to_request_state(),
                    e.to_error_detail(),
                    None,
                    None,
                    start.elapsed().as_millis() as u64,
                );
            }
        };

        match list_helm_releases(&client, scope).await {
            Ok(res) => ScopedResponse::live(
                context_id.clone(),
                generation,
                scope.clone(),
                res,
                start.elapsed().as_millis() as u64,
            ),
            Err(e) => ScopedResponse::failure(
                context_id.clone(),
                generation,
                scope.clone(),
                e.to_request_state(),
                e.to_error_detail(),
                None,
                None,
                start.elapsed().as_millis() as u64,
            ),
        }
    }

    pub async fn list_helm_revisions(
        &self,
        context_id: &ContextId,
        namespace: &str,
        release_name: &str,
    ) -> Result<Vec<HelmReleaseSummary>, ErrorDetail> {
        if let Some(demo) = self.demo_clusters.read().await.get(context_id).cloned() {
            if demo.simulated_offline {
                return Err(ErrorDetail::new(
                    "CLUSTER_OFFLINE",
                    "Cluster unreachable (simulated).",
                    None,
                    true,
                    None,
                ));
            }
            return demo
                .helm_revisions(namespace, release_name)
                .map_err(|msg| ErrorDetail::new("FORBIDDEN", msg, Some(403), false, None));
        }
        let client = self
            .get_or_build_client(context_id)
            .await
            .map_err(|e| e.to_error_detail())?;
        list_helm_release_revisions(&client, namespace, release_name)
            .await
            .map_err(|e| e.to_error_detail())
    }

    pub async fn diff_helm_release_revisions(
        &self,
        context_id: &ContextId,
        namespace: &str,
        release_name: &str,
        from_revision: i32,
        to_revision: i32,
    ) -> Result<HelmRevisionDiff, ErrorDetail> {
        let revisions = self
            .list_helm_revisions(context_id, namespace, release_name)
            .await?;
        let rev_a = revisions
            .iter()
            .find(|r| r.revision == from_revision)
            .ok_or_else(|| {
                ErrorDetail::new(
                    "NOT_FOUND",
                    format!("Helm revision {from_revision} not found for '{release_name}'."),
                    Some(404),
                    false,
                    None,
                )
            })?;
        let rev_b = revisions
            .iter()
            .find(|r| r.revision == to_revision)
            .ok_or_else(|| {
                ErrorDetail::new(
                    "NOT_FOUND",
                    format!("Helm revision {to_revision} not found for '{release_name}'."),
                    Some(404),
                    false,
                    None,
                )
            })?;
        Ok(diff_helm_revisions(rev_a, rev_b))
    }

    pub async fn check_rbac_access(&self, req: RbacCheckRequest) -> RbacCheckResult {
        let verdict = if let Some(demo) = self
            .demo_clusters
            .read()
            .await
            .get(&req.context_id)
            .cloned()
        {
            if demo.simulated_offline {
                RbacVerdict::Unknown {
                    error: "Cluster unreachable (simulated outage).".into(),
                }
            } else {
                demo.rbac_for(&req.verb, &req.resource)
            }
        } else {
            match self.get_or_build_client(&req.context_id).await {
                Ok(client) => check_rbac(&client, &req).await,
                Err(e) => RbacVerdict::Unknown {
                    error: e.to_string(),
                },
            }
        };
        RbacCheckResult {
            request: req,
            verdict,
            checked_at: Utc::now(),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn fetch_logs(
        &self,
        context_id: &ContextId,
        namespace: &str,
        pod_name: &str,
        container: Option<String>,
        previous: bool,
        timestamps: bool,
        tail_lines: i64,
    ) -> Result<Vec<LogLine>, ErrorDetail> {
        if let Some(demo) = self.demo_clusters.read().await.get(context_id).cloned() {
            if demo.simulated_offline {
                return Err(ErrorDetail::new(
                    "CLUSTER_OFFLINE",
                    "Cannot fetch logs while cluster is offline.",
                    None,
                    true,
                    Some("Reconnect and retry.".into()),
                ));
            }
            let c_name = container.unwrap_or_else(|| "main".into());
            let sample = if previous {
                vec![
                    format!(
                        "2026-12-30T19:40:01Z [WARN] [{pod_name}/{c_name}] Memory pressure detected (RSS 482Mi / 512Mi)"
                    ),
                    format!(
                        "2026-12-30T19:40:04Z [ERROR] [{pod_name}/{c_name}] Fatal: out of memory (exit code 137)"
                    ),
                ]
            } else {
                vec![
                    format!(
                        "2026-12-30T19:50:00Z [INFO] [{pod_name}/{c_name}] Starting service on :8080"
                    ),
                    format!(
                        "2026-12-30T19:50:01Z [INFO] [{pod_name}/{c_name}] Connected to upstream readiness checks"
                    ),
                    format!(
                        "2026-12-30T19:50:08Z [INFO] [{pod_name}/{c_name}] GET /healthz 200 OK (1.4ms)"
                    ),
                ]
            };
            return Ok(sample
                .into_iter()
                .enumerate()
                .map(|(i, text)| LogLine {
                    seq: (i + 1) as u64,
                    timestamp: if timestamps {
                        Some(Utc::now().to_rfc3339())
                    } else {
                        None
                    },
                    text,
                })
                .collect());
        }

        let client = self
            .get_or_build_client(context_id)
            .await
            .map_err(|e| e.to_error_detail())?;
        let lines = fetch_pod_logs_once(
            &client, namespace, pod_name, container, previous, timestamps, tail_lines,
        )
        .await
        .map_err(|e| e.to_error_detail())?;
        Ok(lines
            .into_iter()
            .enumerate()
            .map(|(idx, text)| LogLine {
                seq: (idx + 1) as u64,
                timestamp: None,
                text,
            })
            .collect())
    }

    /// Starts a live coalesced log stream emitting <= 20 batches/second (50ms window) to `emit`.
    #[allow(clippy::too_many_arguments)]
    pub async fn start_log_stream<F>(
        &self,
        context_id: ContextId,
        generation: Generation,
        namespace: String,
        pod_name: String,
        container: Option<String>,
        previous: bool,
        timestamps: bool,
        tail_lines: i64,
        emit: F,
    ) -> Result<String, ErrorDetail>
    where
        F: Fn(LogBatch) + Send + Sync + 'static,
    {
        let stream_id = Uuid::new_v4().to_string();
        let cancel = CancellationToken::new();
        self.log_streams.write().await.insert(
            stream_id.clone(),
            ActiveStream {
                cancel: cancel.clone(),
                context_id: context_id.clone(),
            },
        );

        let c_label = container.clone().unwrap_or_else(|| "default".into());
        if let Some(demo) = self.demo_clusters.read().await.get(&context_id).cloned() {
            if demo.simulated_offline {
                return Err(ErrorDetail::new(
                    "CLUSTER_OFFLINE",
                    "Cluster unreachable (simulated).",
                    None,
                    true,
                    None,
                ));
            }
            let sid = stream_id.clone();
            tokio::spawn(async move {
                let mut seq = 1u64;
                let mut ticker = tokio::time::interval(Duration::from_millis(750));
                for _ in 0..20 {
                    tokio::select! {
                        _ = cancel.cancelled() => return,
                        _ = ticker.tick() => {
                            let line = LogLine {
                                seq,
                                timestamp: Some(Utc::now().to_rfc3339()),
                                text: format!("{} [INFO] [{}/{}] heartbeat seq={}", Utc::now().format("%H:%M:%S"), pod_name, c_label, seq),
                            };
                            seq += 1;
                            emit(LogBatch {
                                stream_id: sid.clone(),
                                context_id: context_id.clone(),
                                generation,
                                pod_name: pod_name.clone(),
                                container_name: c_label.clone(),
                                lines: vec![line],
                                dropped_count: 0,
                                ended: false,
                                error: None,
                            });
                        }
                    }
                }
                emit(LogBatch {
                    stream_id: sid,
                    context_id,
                    generation,
                    pod_name,
                    container_name: c_label,
                    lines: Vec::new(),
                    dropped_count: 0,
                    ended: true,
                    error: None,
                });
            });
            return Ok(stream_id);
        }

        let client = self
            .get_or_build_stream_client(&context_id)
            .await
            .map_err(|e| e.to_error_detail())?;

        let sid = stream_id.clone();
        tokio::spawn(async move {
            // Kubernetes may not answer until the container writes its first line, so open the
            // stream here, where the operator can still stop it.
            let opened = tokio::select! {
                _ = cancel.cancelled() => return,
                res = open_pod_log_stream(
                    &client, &namespace, &pod_name, container, previous, timestamps, tail_lines,
                ) => res,
            };
            let mut reader = match opened {
                Ok(reader) => reader,
                Err(e) => {
                    emit(LogBatch {
                        stream_id: sid,
                        context_id,
                        generation,
                        pod_name,
                        container_name: c_label,
                        lines: Vec::new(),
                        dropped_count: 0,
                        ended: true,
                        error: Some(e.to_error_detail()),
                    });
                    return;
                }
            };
            let mut seq = 1u64;
            let mut buffer: Vec<LogLine> = Vec::with_capacity(256);
            let mut flush_tick = tokio::time::interval(Duration::from_millis(55));
            loop {
                tokio::select! {
                    _ = cancel.cancelled() => break,
                    _ = flush_tick.tick() => {
                        if !buffer.is_empty() {
                            let lines = std::mem::take(&mut buffer);
                            emit(LogBatch {
                                stream_id: sid.clone(),
                                context_id: context_id.clone(),
                                generation,
                                pod_name: pod_name.clone(),
                                container_name: c_label.clone(),
                                lines,
                                dropped_count: 0,
                                ended: false,
                                error: None,
                            });
                        }
                    }
                    res = read_next_log_line(&mut reader) => {
                        match res {
                            Ok(Some(text)) => {
                                buffer.push(LogLine { seq, timestamp: None, text });
                                seq += 1;
                                if buffer.len() >= 500 {
                                    let lines = std::mem::take(&mut buffer);
                                    emit(LogBatch {
                                        stream_id: sid.clone(),
                                        context_id: context_id.clone(),
                                        generation,
                                        pod_name: pod_name.clone(),
                                        container_name: c_label.clone(),
                                        lines,
                                        dropped_count: 0,
                                        ended: false,
                                        error: None,
                                    });
                                }
                            }
                            Ok(None) => {
                                if !buffer.is_empty() {
                                    let lines = std::mem::take(&mut buffer);
                                    emit(LogBatch {
                                        stream_id: sid.clone(),
                                        context_id: context_id.clone(),
                                        generation,
                                        pod_name: pod_name.clone(),
                                        container_name: c_label.clone(),
                                        lines,
                                        dropped_count: 0,
                                        ended: false,
                                        error: None,
                                    });
                                }
                                emit(LogBatch {
                                    stream_id: sid,
                                    context_id,
                                    generation,
                                    pod_name,
                                    container_name: c_label,
                                    lines: Vec::new(),
                                    dropped_count: 0,
                                    ended: true,
                                    error: None,
                                });
                                break;
                            }
                            Err(e) => {
                                emit(LogBatch {
                                    stream_id: sid,
                                    context_id,
                                    generation,
                                    pod_name,
                                    container_name: c_label,
                                    lines: Vec::new(),
                                    dropped_count: 0,
                                    ended: true,
                                    error: Some(ErrorDetail::new("LOG_STREAM_ERROR", e.to_string(), None, true, Some("Retry log stream.".into()))),
                                });
                                break;
                            }
                        }
                    }
                }
            }
        });

        Ok(stream_id)
    }

    pub async fn stop_log_stream(&self, stream_id: &str) {
        if let Some(s) = self.log_streams.write().await.remove(stream_id) {
            s.cancel.cancel();
        }
    }

    /// Ends everything still bound to a context: log and AI streams, staged manifests,
    /// port-forwards and pending previews.
    async fn release_context(&self, context_id: &ContextId) {
        self.cancel_streams_for_context(context_id).await;
        self.cancel_ai_for_context(context_id).await;
        self.stop_port_forwards_for_context(context_id).await;
        self.pending_previews
            .write()
            .await
            .retain(|_, p| &p.context_id != context_id);
    }

    async fn cancel_streams_for_context(&self, context_id: &ContextId) {
        let mut guard = self.log_streams.write().await;
        let ids: Vec<String> = guard
            .iter()
            .filter(|(_, s)| &s.context_id == context_id)
            .map(|(id, _)| id.clone())
            .collect();
        for id in ids {
            if let Some(s) = guard.remove(&id) {
                s.cancel.cancel();
            }
        }
    }

    /// Runs a single interactive pod command natively over kube-rs Pod exec WebSocket (zero kubectl).
    /// Enforces Write Mode on the backend because Pod Exec can modify container state.
    pub async fn exec_pod_command(
        &self,
        context_id: &ContextId,
        namespace: &str,
        pod_name: &str,
        container: Option<String>,
        command: Vec<String>,
    ) -> Result<String, ErrorDetail> {
        if command.is_empty() {
            return Err(ErrorDetail::new(
                "INVALID_COMMAND",
                "Command cannot be empty",
                Some(422),
                false,
                None,
            ));
        }

        let activity_id = Uuid::new_v4().to_string();
        let correlation_id = Uuid::new_v4().to_string();
        let container_label = container.clone().unwrap_or_else(|| "default".to_string());
        let cmd_preview = wackops_diagnostics::redact_text(&command.join(" "));

        // Hard backend Read-Only guard: Exec is arbitrary code execution and can mutate container state.
        let wm = self.get_write_mode(context_id).await;
        if !wm.enabled {
            let err = ErrorDetail::new(
                "READ_ONLY_GUARD",
                "Blocked: Pod Exec can modify container state and requires Write Mode for this context.",
                None,
                false,
                Some("Enable Write Mode in the top bar, confirm the container and command, then retry.".into()),
            );
            self.record_exec_activity(
                context_id,
                namespace,
                pod_name,
                &container_label,
                &cmd_preview,
                &activity_id,
                &correlation_id,
                "blocked",
                Some(&err.message),
            );
            return Err(err);
        }

        if let Some(demo) = self.demo_clusters.read().await.get(context_id).cloned() {
            if demo.simulated_offline {
                let err = ErrorDetail::new(
                    "CLUSTER_OFFLINE",
                    "Cluster unreachable (simulated).",
                    None,
                    true,
                    None,
                );
                self.record_exec_activity(
                    context_id,
                    namespace,
                    pod_name,
                    &container_label,
                    &cmd_preview,
                    &activity_id,
                    &correlation_id,
                    "failed",
                    Some(&err.message),
                );
                return Err(err);
            }
            if demo.rbac_restricted {
                let err = ErrorDetail::new(
                    "FORBIDDEN",
                    "Restricted ServiceAccount cannot exec into pods (pods/exec denied).",
                    Some(403),
                    false,
                    None,
                );
                self.record_exec_activity(
                    context_id,
                    namespace,
                    pod_name,
                    &container_label,
                    &cmd_preview,
                    &activity_id,
                    &correlation_id,
                    "denied",
                    Some(&err.message),
                );
                return Err(err);
            }
            self.record_exec_activity(
                context_id,
                namespace,
                pod_name,
                &container_label,
                &cmd_preview,
                &activity_id,
                &correlation_id,
                "succeeded",
                None,
            );
            return Ok(format!(
                "[demo-exec {namespace}/{pod_name}]$ {}\nuid=1000(app) gid=1000(app) groups=1000(app)\n",
                command.join(" ")
            ));
        }

        let client = match self.get_or_build_stream_client(context_id).await {
            Ok(c) => c,
            Err(e) => {
                let err = e.to_error_detail();
                self.record_exec_activity(
                    context_id,
                    namespace,
                    pod_name,
                    &container_label,
                    &cmd_preview,
                    &activity_id,
                    &correlation_id,
                    "failed",
                    Some(&err.message),
                );
                return Err(err);
            }
        };
        let pods: Api<Pod> = Api::namespaced(client, namespace);
        let mut ap = AttachParams::default()
            .stdout(true)
            .stderr(true)
            .stdin(false)
            .tty(false);
        if let Some(c) = container {
            ap = ap.container(c);
        }
        let opened = tokio::time::timeout(STREAM_OPEN_TIMEOUT, pods.exec(pod_name, command, &ap))
            .await
            .map_err(|_| KubeError::Timeout("pod exec did not start".into()))
            .and_then(|opened| opened.map_err(KubeError::from_kube));
        let mut attached = match opened {
            Ok(a) => a,
            Err(e) => {
                let err = e.to_error_detail();
                self.record_exec_activity(
                    context_id,
                    namespace,
                    pod_name,
                    &container_label,
                    &cmd_preview,
                    &activity_id,
                    &correlation_id,
                    if err.http_status == Some(403) {
                        "denied"
                    } else {
                        "failed"
                    },
                    Some(&err.message),
                );
                return Err(err);
            }
        };

        const MAX_EXEC_OUTPUT_BYTES: u64 = 256 * 1024;
        let stdout_opt = attached.stdout();
        let stderr_opt = attached.stderr();
        let status_opt = attached.take_status();

        let read_streams = async {
            let read_out = async {
                let mut buf = Vec::new();
                if let Some(stdout) = stdout_opt {
                    let _ = stdout.take(MAX_EXEC_OUTPUT_BYTES).read_to_end(&mut buf).await;
                }
                buf
            };
            let read_err = async {
                let mut buf = Vec::new();
                if let Some(stderr) = stderr_opt {
                    let _ = stderr.take(MAX_EXEC_OUTPUT_BYTES).read_to_end(&mut buf).await;
                }
                buf
            };
            let (out_buf, err_buf) = tokio::join!(read_out, read_err);
            let status = match status_opt {
                Some(fut) => fut.await,
                None => None,
            };
            let _ = attached.join().await;
            (out_buf, err_buf, status)
        };

        let (out_buf, err_buf, status_res) =
            match tokio::time::timeout(Duration::from_secs(30), read_streams).await {
                Ok(v) => v,
                Err(_) => {
                    let err = ErrorDetail::new(
                        "EXEC_TIMEOUT",
                        "Pod exec command timed out after 30 seconds.",
                        None,
                        true,
                        Some("Use non-interactive commands that exit cleanly.".into()),
                    );
                    self.record_exec_activity(
                        context_id,
                        namespace,
                        pod_name,
                        &container_label,
                        &cmd_preview,
                        &activity_id,
                        &correlation_id,
                        "failed",
                        Some(&err.message),
                    );
                    return Err(err);
                }
            };

        let mut output = String::from_utf8_lossy(&out_buf).to_string();
        if out_buf.len() as u64 >= MAX_EXEC_OUTPUT_BYTES {
            output.push_str("\n[output truncated at 256 KiB]");
        }
        if !err_buf.is_empty() {
            if !output.is_empty() {
                output.push('\n');
            }
            output.push_str(&String::from_utf8_lossy(&err_buf));
        }

        let failure = match status_res {
            Some(status) if status.status.as_deref() == Some("Failure") => Some((
                "EXEC_NONZERO_EXIT",
                status
                    .message
                    .unwrap_or_else(|| "Command exited with non-zero status".to_string()),
            )),
            Some(_) => None,
            None => Some((
                "EXEC_STATUS_UNKNOWN",
                "The connection closed before the command reported its exit status. It may still have run.".to_string(),
            )),
        };
        if let Some((code, msg)) = failure {
            // Session Activity is saved to disk, so it gets the exit status but never the output.
            self.record_exec_activity(
                context_id,
                namespace,
                pod_name,
                &container_label,
                &cmd_preview,
                &activity_id,
                &correlation_id,
                "failed",
                Some(&msg),
            );
            let detail_msg = if output.trim().is_empty() {
                msg
            } else {
                format!("{msg}\n{output}")
            };
            return Err(ErrorDetail::new(code, detail_msg, None, false, None));
        }

        self.record_exec_activity(
            context_id,
            namespace,
            pod_name,
            &container_label,
            &cmd_preview,
            &activity_id,
            &correlation_id,
            "succeeded",
            None,
        );
        Ok(output)
    }

    /// Starts a loopback-only (127.0.0.1) native kube-rs port-forward.
    pub async fn start_port_forward(
        &self,
        context_id: ContextId,
        namespace: String,
        pod_name: String,
        remote_port: u16,
        local_port: u16,
    ) -> Result<PortForwardInfo, ErrorDetail> {
        if remote_port == 0 {
            return Err(ErrorDetail::new(
                "INVALID_PORT",
                "Pod remote port must be between 1 and 65535.",
                Some(422),
                false,
                None,
            ));
        }

        if let Some(demo) = self.demo_clusters.read().await.get(&context_id).cloned() {
            if demo.simulated_offline {
                return Err(ErrorDetail::new(
                    "CLUSTER_OFFLINE",
                    "Cannot start port-forward while cluster is offline (simulated).",
                    None,
                    true,
                    None,
                ));
            }
            if demo.rbac_restricted {
                return Err(ErrorDetail::new(
                    "FORBIDDEN",
                    "Restricted ServiceAccount cannot port-forward to pods (pods/portforward denied).",
                    Some(403),
                    false,
                    None,
                ));
            }
        }

        let is_demo = self.demo_clusters.read().await.contains_key(&context_id);
        let client_opt = if is_demo {
            None
        } else {
            let client = self
                .get_or_build_client(&context_id)
                .await
                .map_err(|e| e.to_error_detail())?;
            // Verify RBAC / reachability before advertising an active forward
            match check_rbac(
                &client,
                &RbacCheckRequest {
                    context_id: context_id.clone(),
                    namespace: Some(namespace.clone()),
                    verb: "create".into(),
                    group: String::new(),
                    resource: "pods".into(),
                    subresource: Some("portforward".into()),
                    name: Some(pod_name.clone()),
                },
            )
            .await
            {
                RbacVerdict::Denied { reason } => {
                    return Err(ErrorDetail::new(
                        "FORBIDDEN",
                        format!("RBAC denied pods/portforward: {reason}"),
                        Some(403),
                        false,
                        None,
                    ));
                }
                RbacVerdict::Unknown { error } => {
                    return Err(ErrorDetail::new(
                        "CLUSTER_OFFLINE",
                        format!("Cannot verify port-forward access: {error}"),
                        None,
                        true,
                        Some("Verify cluster connectivity and retry.".into()),
                    ));
                }
                RbacVerdict::Allowed => {}
            }
            Some(
                self.get_or_build_stream_client(&context_id)
                    .await
                    .map_err(|e| e.to_error_detail())?,
            )
        };

        let bind_addr = format!("127.0.0.1:{local_port}");
        let listener = TcpListener::bind(&bind_addr).await.map_err(|e| {
            ErrorDetail::new(
                "PORT_BIND_ERROR",
                format!("Failed to bind local address {bind_addr}: {e}"),
                None,
                false,
                Some("Choose a different local port or pass 0 for an ephemeral port.".into()),
            )
        })?;
        let actual_port = listener
            .local_addr()
            .map(|a| a.port())
            .unwrap_or(local_port);

        let id = Uuid::new_v4().to_string();
        let cancel = CancellationToken::new();
        let info = PortForwardInfo {
            id: id.clone(),
            context_id: context_id.clone(),
            namespace: namespace.clone(),
            pod_name: pod_name.clone(),
            remote_port,
            local_port: actual_port,
            bind_address: format!("127.0.0.1:{actual_port}"),
            active: true,
            started_at: Utc::now(),
        };

        let task_cancel = cancel.clone();
        let diag = Arc::clone(&self.diagnostics);
        tokio::spawn(async move {
            loop {
                let (local_stream, _) = tokio::select! {
                    _ = task_cancel.cancelled() => break,
                    accepted = listener.accept() => match accepted {
                        Ok(accepted) => accepted,
                        Err(_) => break,
                    },
                };
                let Some(client) = client_opt.clone() else {
                    continue;
                };
                let pods: Api<Pod> = Api::namespaced(client, &namespace);
                let target = format!("{namespace}/{pod_name}:{remote_port}");
                let (pod_name, cancel) = (pod_name.clone(), task_cancel.clone());
                let diag = Arc::clone(&diag);
                tokio::spawn(async move {
                    let forwarded =
                        forward_connection(&pods, &pod_name, remote_port, local_stream, &cancel);
                    if let Err(e) = forwarded.await {
                        diag.record(
                            "WARN",
                            "port-forward",
                            &format!("Port-forward tunnel to {target} failed: {e}"),
                        );
                    }
                });
            }
        });

        self.port_forwards.write().await.insert(
            id,
            ActivePortForward {
                info: info.clone(),
                cancel,
            },
        );
        self.diagnostics.record(
            "INFO",
            "port-forward",
            &format!(
                "Started loopback port-forward {} -> {}/{}:{}",
                info.bind_address, info.namespace, info.pod_name, info.remote_port
            ),
        );
        Ok(info)
    }

    pub async fn stop_port_forward(&self, id: &str) {
        if let Some(pf) = self.port_forwards.write().await.remove(id) {
            pf.cancel.cancel();
        }
    }

    pub async fn list_port_forwards(&self) -> Vec<PortForwardInfo> {
        self.port_forwards
            .read()
            .await
            .values()
            .map(|p| p.info.clone())
            .collect()
    }

    async fn stop_port_forwards_for_context(&self, context_id: &ContextId) {
        let mut guard = self.port_forwards.write().await;
        let ids: Vec<String> = guard
            .iter()
            .filter(|(_, pf)| &pf.info.context_id == context_id)
            .map(|(id, _)| id.clone())
            .collect();
        for id in ids {
            if let Some(pf) = guard.remove(&id) {
                pf.cancel.cancel();
            }
        }
    }

    async fn cache_preview(
        &self,
        req: &MutationRequest,
        preview: &ActionPreview,
        namespaced: bool,
    ) {
        let now = Instant::now();
        let hash = mutation_payload_hash(req);
        let mut guard = self.pending_previews.write().await;
        guard.retain(|_, v| now.duration_since(v.created_at) < PREVIEW_TTL);
        guard.insert(
            preview.preview_id.clone(),
            CachedPreviewEntry {
                context_id: req.context_id.clone(),
                target: preview.target.clone(),
                namespaced,
                payload_hash: hash,
                mutation_kind: preview.mutation_kind,
                requires_typed_confirmation: preview.requires_typed_confirmation,
                can_execute: preview.can_execute,
                change: blast::change_of(req, preview),
                keeps_gpus: blast::keeps_gpus(preview),
                created_at: now,
            },
        );
    }

    pub async fn preview_action(&self, req: MutationRequest) -> Result<ActionPreview, ErrorDetail> {
        let wm = self.get_write_mode(&req.context_id).await;
        if let Some(demo) = self
            .demo_clusters
            .read()
            .await
            .get(&req.context_id)
            .cloned()
        {
            if demo.simulated_offline {
                return Err(ErrorDetail::new(
                    "CLUSTER_OFFLINE",
                    "Cannot preview mutations while cluster is offline.",
                    None,
                    true,
                    None,
                ));
            }
            let requested = req;
            let mut req = requested.clone();
            if req.mutation_kind == MutationKind::PatchYaml
                && demo.detail_for(&req.target).is_none()
            {
                req.mutation_kind = MutationKind::CreateYaml;
            }
            let mut after = None;
            let rbac = demo.rbac_for(req.mutation_kind.k8s_verb(), &req.target.plural);
            let mut diff_lines = Vec::new();
            let mut impact_lines = Vec::new();
            let mut security_warnings = Vec::new();
            let mut is_noop = false;
            let summary = match req.mutation_kind {
                MutationKind::Scale => {
                    let current = demo
                        .resources
                        .iter()
                        .find(|r| {
                            r.resource_ref.name == req.target.name
                                && r.resource_ref.kind == req.target.kind
                                && r.resource_ref.namespace == req.target.namespace
                        })
                        .and_then(|r| r.replicas_desired)
                        .unwrap_or(1);
                    let desired = req.desired_replicas.unwrap_or(current).max(0);
                    is_noop = current == desired;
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
                    impact_lines.push(format!("Desired replicas change: {current} -> {desired}."));
                    format!(
                        "Scale {} '{}' replicas {} -> {}",
                        req.target.kind, req.target.name, current, desired
                    )
                }
                MutationKind::Restart => {
                    diff_lines.push(SemanticDiffLine {
                        kind: DiffLineKind::Modified,
                        path: "spec.template.metadata.annotations.restartedAt".into(),
                        old_value: None,
                        new_value: Some(Utc::now().to_rfc3339()),
                        display: "Trigger rolling restart annotation".into(),
                    });
                    impact_lines.push("Rolls pods according to workload update strategy.".into());
                    format!("Rollout restart {} '{}'", req.target.kind, req.target.name)
                }
                MutationKind::Delete => {
                    diff_lines.push(SemanticDiffLine {
                        kind: DiffLineKind::Removed,
                        path: format!("{}/{}", req.target.kind, req.target.name),
                        old_value: Some(req.target.name.clone()),
                        new_value: None,
                        display: format!("- {} {}", req.target.kind, req.target.name),
                    });
                    impact_lines.push(format!(
                        "Deletes {} '{}' in {}.",
                        req.target.kind,
                        req.target.name,
                        req.target.namespace.as_deref().unwrap_or("cluster")
                    ));
                    format!("Delete {} '{}'", req.target.kind, req.target.name)
                }
                MutationKind::PatchConfigMap => {
                    let ns = req.target.namespace.clone().unwrap_or_default();
                    let old = demo
                        .config_maps
                        .get(&(ns, req.target.name.clone()))
                        .cloned()
                        .unwrap_or_default();
                    let new = req.config_map_data.clone().unwrap_or_default();
                    diff_lines = wackops_kube::client::diff_string_maps("data", &old, &new);
                    is_noop = diff_lines.is_empty();
                    impact_lines.push("Updates ConfigMap key/value entries.".into());
                    format!(
                        "Update ConfigMap '{}' ({} key changes)",
                        req.target.name,
                        diff_lines.len()
                    )
                }
                MutationKind::ApplyYaml | MutationKind::PatchYaml | MutationKind::CreateYaml => {
                    let yaml_str = req.yaml_content.as_deref().ok_or_else(|| {
                        ErrorDetail::new(
                            "INVALID_INPUT",
                            "YAML payload is required.",
                            Some(422),
                            false,
                            None,
                        )
                    })?;
                    let parsed = parse_single_yaml_document(yaml_str)
                        .map_err(|e| e.to_error_detail())?;
                    let namespaced = req.target.namespace.is_some();
                    validate_manifest_target_identity(&parsed, &req.target, namespaced)
                        .map_err(|e| e.to_error_detail())?;
                    if requested.mutation_kind == MutationKind::PatchYaml {
                        refuse_placeholders(&parsed).map_err(|e| e.to_error_detail())?;
                    }
                    let creates = req.mutation_kind == MutationKind::CreateYaml;
                    let existing_val = demo
                        .detail_for(&req.target)
                        .filter(|_| !creates)
                        .and_then(|d| serde_yaml_ng::from_str::<serde_json::Value>(&d.yaml).ok());
                    let base = existing_val
                        .clone()
                        .unwrap_or_else(|| serde_json::Value::Object(serde_json::Map::new()));
                    let partial = req.mutation_kind == MutationKind::PatchYaml;
                    let result = if partial {
                        merge_partial(&base, &partial_change(&parsed, &req.target))
                    } else {
                        parsed
                    };
                    diff_lines = diff_json_values("", &base, &result);
                    is_noop = !creates && diff_lines.is_empty();
                    security_warnings =
                        lint_k8s_security_risks(&req.target.kind, existing_val.as_ref(), &result);
                    after = Some(result);
                    impact_lines.push("Validated manifest change in demo sandbox.".into());
                    format!(
                        "{} YAML for {} '{}'",
                        match (creates, partial) {
                            (true, _) => "Create",
                            (_, true) => "Change with",
                            _ => "Apply",
                        },
                        req.target.kind,
                        req.target.name
                    )
                }
                MutationKind::SuspendCronJob | MutationKind::ResumeCronJob => {
                    let suspend = req.mutation_kind == MutationKind::SuspendCronJob;
                    let current = demo
                        .detail_for(&req.target)
                        .is_some_and(|detail| is_suspended(&detail.summary));
                    is_noop = current == suspend;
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
                        "Prevents future scheduled Job executions; running Jobs are not terminated."
                            .into()
                    } else {
                        "Re-enables future scheduled Job executions on this CronJob.".into()
                    });
                    format_mutation_summary(&req)
                }
                MutationKind::RolloutUndo => {
                    impact_lines.push("Validated manifest change in demo sandbox.".into());
                    format!(
                        "{:?} on {} '{}'",
                        req.mutation_kind, req.target.kind, req.target.name
                    )
                }
            };

            let requires_typed_confirmation = req
                .mutation_kind
                .requires_typed_confirmation(&req.target.kind, req.desired_replicas)
                || !security_warnings.is_empty();
            let blocked_reason = if is_noop {
                Some("No-op change: target already matches requested state.".into())
            } else if !wm.enabled {
                Some(
                    "Read-Only mode is active. Enable Write Mode for this context to execute."
                        .into(),
                )
            } else if let RbacVerdict::Denied { ref reason } = rbac {
                Some(format!("RBAC denied by API server: {reason}"))
            } else {
                None
            };
            let detail = demo.detail_for(&req.target);
            let git_patch = detail.as_ref().filter(|_| !is_noop).and_then(|detail| {
                let live = parse_single_yaml_document(&detail.yaml).ok()?;
                let now = Utc::now().to_rfc3339();
                build_git_patch(&live, after.as_ref(), &detail.summary, &req, &summary, &now).ok()
            });
            let preview = ActionPreview {
                preview_id: Uuid::new_v4().to_string(),
                context_id: req.context_id.clone(),
                target: req.target.clone(),
                mutation_kind: req.mutation_kind,
                summary,
                impact_lines,
                diff_lines,
                security_warnings,
                dry_run_passed: true,
                dry_run_message: "Demo sandbox dry-run validation passed.".into(),
                rbac_verdict: rbac,
                write_mode_active: wm.enabled,
                is_noop,
                requires_typed_confirmation,
                can_execute: blocked_reason.is_none(),
                blocked_reason,
                gitops_owner: detail.as_ref().and_then(|d| d.gitops_owner.clone()),
                git_patch,
            };
            let namespaced = req.target.namespace.is_some();
            self.cache_preview(&requested, &preview, namespaced).await;
            return Ok(preview);
        }

        let (resolved_target, namespaced) = self.resolve_target_ref(&req.target).await;
        let mut resolved_req = req;
        resolved_req.target = resolved_target;
        if !namespaced {
            resolved_req.target.namespace = None;
        }
        let client = self
            .get_or_build_client(&resolved_req.context_id)
            .await
            .map_err(|e| e.to_error_detail())?;
        let preview = preview_mutation(&client, &resolved_req, wm.enabled, namespaced)
            .await
            .map_err(|e| e.to_error_detail())?;
        self.cache_preview(&resolved_req, &preview, namespaced)
            .await;
        Ok(preview)
    }

    /// Removes and returns the preview that allows `req`, so each preview can run one change.
    /// It stays available when the typed name is wrong, so the operator can correct a typo.
    async fn take_approved_preview(
        &self,
        req: &MutationRequest,
        confirmation_text: Option<&str>,
    ) -> Result<CachedPreviewEntry, ErrorDetail> {
        let Some(pid) = req.preview_id.as_deref() else {
            return Err(ErrorDetail::new(
                "PREVIEW_REQUIRED",
                "Every change must be previewed before it runs.",
                Some(422),
                false,
                None,
            ));
        };
        let expected_hash = mutation_payload_hash(req);
        let mut previews = self.pending_previews.write().await;
        let matches = previews.get(pid).is_some_and(|entry| {
            entry.context_id == req.context_id
                && entry.created_at.elapsed() < PREVIEW_TTL
                && entry.payload_hash == expected_hash
        });
        let Some(entry) = matches.then(|| previews.remove(pid)).flatten() else {
            return Err(ErrorDetail::new(
                "PREVIEW_MISMATCH",
                "Execution rejected: preview expired, context changed, or payload drifted from the previewed diff. Refresh the preview before applying.",
                Some(409),
                false,
                None,
            ));
        };
        if !entry.can_execute {
            return Err(ErrorDetail::new(
                "PREVIEW_BLOCKED",
                "Execution rejected: the preview did not allow this change. Refresh the preview and check why it was blocked.",
                Some(409),
                false,
                None,
            ));
        }
        if entry.requires_typed_confirmation && confirmation_text != Some(req.target.name.as_str())
        {
            previews.insert(pid.to_string(), entry);
            return Err(ErrorDetail::new(
                "CONFIRMATION_REQUIRED",
                format!(
                    "This action requires typing the exact resource name '{}'.",
                    req.target.name
                ),
                None,
                false,
                None,
            ));
        }
        Ok(entry)
    }

    pub async fn execute_action(
        &self,
        req: MutationRequest,
        confirmation_text: Option<String>,
    ) -> ActionExecutionResult {
        let activity_id = Uuid::new_v4().to_string();
        let correlation_id = Uuid::new_v4().to_string();
        let wm = self.get_write_mode(&req.context_id).await;

        // Hard backend Write Mode guard
        if !wm.enabled {
            let err = ErrorDetail::new(
                "READ_ONLY_GUARD",
                "Blocked: context is in Read-Only mode. Enable Write Mode before executing changes.",
                None,
                false,
                None,
            );
            self.record_activity(
                &req,
                &activity_id,
                &correlation_id,
                "blocked",
                Some(&err.message),
            );
            return ActionExecutionResult {
                activity_id,
                correlation_id,
                succeeded: false,
                message: err.message.clone(),
                error: Some(err),
                updated_resource_version: None,
            };
        }

        // Verify preview binding so the executed payload cannot drift from the previewed manifest
        let mut preview_check_req = req.clone();
        if !self.demo_clusters.read().await.contains_key(&req.context_id) {
            let (resolved_target, namespaced) = self.resolve_target_ref(&req.target).await;
            preview_check_req.target = resolved_target;
            if !namespaced {
                preview_check_req.target.namespace = None;
            }
        }
        let approved = self
            .take_approved_preview(&preview_check_req, confirmation_text.as_deref())
            .await;
        let approved = match approved {
            Ok(approved) => approved,
            Err(err) => {
                self.record_activity(
                    &req,
                    &activity_id,
                    &correlation_id,
                    "blocked",
                    Some(&err.message),
                );
                return ActionExecutionResult {
                    activity_id,
                    correlation_id,
                    succeeded: false,
                    message: err.message.clone(),
                    error: Some(err),
                    updated_resource_version: None,
                };
            }
        };
        // Run against the exact object and version the operator saw in the preview
        let mut req = req;
        req.target = approved.target;
        req.mutation_kind = approved.mutation_kind;

        // Demo execution
        if self
            .demo_clusters
            .read()
            .await
            .contains_key(&req.context_id)
        {
            let mut demos = self.demo_clusters.write().await;
            let demo = demos.get_mut(&req.context_id).unwrap();
            if demo.simulated_offline {
                let err = ErrorDetail::new(
                    "CLUSTER_OFFLINE",
                    "Cluster unreachable (simulated).",
                    None,
                    true,
                    None,
                );
                self.record_activity(
                    &req,
                    &activity_id,
                    &correlation_id,
                    "failed",
                    Some(&err.message),
                );
                return ActionExecutionResult {
                    activity_id,
                    correlation_id,
                    succeeded: false,
                    message: err.message.clone(),
                    error: Some(err),
                    updated_resource_version: None,
                };
            }
            if let RbacVerdict::Denied { reason } =
                demo.rbac_for(req.mutation_kind.k8s_verb(), &req.target.plural)
            {
                let err = ErrorDetail::new("FORBIDDEN", reason, Some(403), false, None);
                self.record_activity(
                    &req,
                    &activity_id,
                    &correlation_id,
                    "denied",
                    Some(&err.message),
                );
                return ActionExecutionResult {
                    activity_id,
                    correlation_id,
                    succeeded: false,
                    message: err.message.clone(),
                    error: Some(err),
                    updated_resource_version: None,
                };
            }
            match req.mutation_kind {
                MutationKind::Scale => {
                    let desired = req.desired_replicas.unwrap_or(1).max(0);
                    let is_unchanged = demo.resources.iter().any(|r| {
                        r.resource_ref.name == req.target.name
                            && r.resource_ref.kind == req.target.kind
                            && r.resource_ref.namespace == req.target.namespace
                            && r.replicas_desired == Some(desired)
                    });
                    if is_unchanged {
                        let err = ErrorDetail::new(
                            "NOOP_BLOCKED",
                            "No-op scale change rejected.",
                            None,
                            false,
                            None,
                        );
                        return ActionExecutionResult {
                            activity_id,
                            correlation_id,
                            succeeded: false,
                            message: err.message.clone(),
                            error: Some(err),
                            updated_resource_version: None,
                        };
                    }
                    demo.scale(&req.target, desired);
                }
                MutationKind::Delete => demo.delete(&req.target),
                MutationKind::PatchConfigMap => {
                    let ns = req.target.namespace.clone().unwrap_or_default();
                    let new_data = req.config_map_data.clone().unwrap_or_default();
                    demo.config_maps
                        .insert((ns, req.target.name.clone()), new_data);
                }
                MutationKind::SuspendCronJob | MutationKind::ResumeCronJob => {
                    let suspend = req.mutation_kind == MutationKind::SuspendCronJob;
                    if let Some(r) = demo.resources.iter_mut().find(|r| {
                        r.resource_ref.name == req.target.name
                            && r.resource_ref.kind == req.target.kind
                            && r.resource_ref.namespace == req.target.namespace
                    }) {
                        let (field, label, health) = if suspend {
                            ("Yes", "Suspended", wackops_domain::HealthStatus::Warning)
                        } else {
                            ("No", "Scheduled", wackops_domain::HealthStatus::Healthy)
                        };
                        r.summary_fields.insert("Suspended".into(), field.into());
                        r.status_label = label.into();
                        r.health = health;
                    }
                }
                _ => {}
            }
            drop(demos);
            let msg = format_mutation_summary(&req);
            self.record_activity(&req, &activity_id, &correlation_id, "succeeded", None);
            return ActionExecutionResult {
                activity_id,
                correlation_id,
                succeeded: true,
                message: msg,
                error: None,
                updated_resource_version: Some("1002".into()),
            };
        }

        // Live Kubernetes API execution
        let client = match self.client_for(&req.context_id, ClientUse::Writes).await {
            Ok(c) => c,
            Err(e) => {
                let err = e.to_error_detail();
                self.record_activity(
                    &req,
                    &activity_id,
                    &correlation_id,
                    "failed",
                    Some(&err.message),
                );
                return ActionExecutionResult {
                    activity_id,
                    correlation_id,
                    succeeded: false,
                    message: err.message.clone(),
                    error: Some(err),
                    updated_resource_version: None,
                };
            }
        };

        match execute_mutation(&client, &req, approved.namespaced).await {
            Ok(mut res) => {
                res.activity_id = activity_id.clone();
                res.correlation_id = correlation_id.clone();
                // Invalidate cached lists for this context so Command Palette & cache stay truthful
                if let Some(rt) = self.contexts.write().await.get_mut(&req.context_id) {
                    let prefix = format!("{}|{}|", req.target.api_version, req.target.plural);
                    rt.cached_resources.retain(|k, _| !k.starts_with(&prefix));
                }
                self.record_activity(&req, &activity_id, &correlation_id, "succeeded", None);
                res
            }
            Err(e) => {
                let mut err = e.to_error_detail();
                let outcome = if e.outcome_unknown() {
                    err.code = "OUTCOME_UNKNOWN".into();
                    "unknown"
                } else {
                    "failed"
                };
                self.record_activity(
                    &req,
                    &activity_id,
                    &correlation_id,
                    outcome,
                    Some(&err.message),
                );
                ActionExecutionResult {
                    activity_id,
                    correlation_id,
                    succeeded: false,
                    message: err.message.clone(),
                    error: Some(err),
                    updated_resource_version: None,
                }
            }
        }
    }

    fn record_activity(
        &self,
        req: &MutationRequest,
        activity_id: &str,
        correlation_id: &str,
        outcome: &str,
        error_msg: Option<&str>,
    ) {
        let entry = ActivityEntry {
            id: activity_id.to_string(),
            timestamp: Utc::now(),
            context_id: req.context_id.as_str().to_string(),
            namespace: req.target.namespace.clone(),
            kind: req.target.kind.clone(),
            name: req.target.name.clone(),
            action: format_mutation_action_name(req.mutation_kind).to_string(),
            summary: format_mutation_summary(req),
            outcome: outcome.to_string(),
            error_message: error_msg.map(String::from),
            correlation_id: correlation_id.to_string(),
            ai: None,
        };
        let _ = self.storage.record_activity(&entry);
    }

    #[allow(clippy::too_many_arguments)]
    fn record_exec_activity(
        &self,
        context_id: &ContextId,
        namespace: &str,
        pod_name: &str,
        container: &str,
        command_redacted: &str,
        activity_id: &str,
        correlation_id: &str,
        outcome: &str,
        error_msg: Option<&str>,
    ) {
        let entry = ActivityEntry {
            id: activity_id.to_string(),
            timestamp: Utc::now(),
            context_id: context_id.as_str().to_string(),
            namespace: Some(namespace.to_string()),
            kind: "Pod".to_string(),
            name: pod_name.to_string(),
            action: "Exec".to_string(),
            summary: format!(
                "Exec in Pod '{pod_name}' (container '{container}'): {command_redacted}"
            ),
            outcome: outcome.to_string(),
            error_message: error_msg.map(String::from),
            correlation_id: correlation_id.to_string(),
            ai: None,
        };
        let _ = self.storage.record_activity(&entry);
    }

    pub async fn build_home_overview(
        &self,
        context_id: &ContextId,
        generation: Generation,
        scope: &NamespaceScope,
    ) -> HomeOverview {
        let (
            gpu_faults,
            mut nodes_res,
            mut pods_res,
            deps_res,
            sts_res,
            ds_res,
            cj_res,
            jobs_res,
            events_res,
            ai_services,
            slices,
        ) = tokio::join!(
            self.gpu_faults(context_id),
            self.list_resources(
                context_id,
                generation,
                "nodes",
                Some("v1"),
                &NamespaceScope::ClusterScoped,
            ),
            self.list_resources(context_id, generation, "pods", Some("v1"), scope),
            self.list_resources(
                context_id,
                generation,
                "deployments",
                Some("apps/v1"),
                scope,
            ),
            self.list_resources(
                context_id,
                generation,
                "statefulsets",
                Some("apps/v1"),
                scope,
            ),
            self.list_resources(
                context_id,
                generation,
                "daemonsets",
                Some("apps/v1"),
                scope,
            ),
            self.list_resources(context_id, generation, "cronjobs", Some("batch/v1"), scope),
            self.list_resources(context_id, generation, "jobs", Some("batch/v1"), scope),
            self.list_events_scoped(context_id, generation, scope),
            self.known_ai_services(context_id, scope),
            self.read_slices(context_id, None),
        );

        let (ctx_name, is_demo, k8s_ver, conn_state, last_contact, ctx_err) = self
            .contexts
            .read()
            .await
            .get(context_id)
            .map(|r| {
                (
                    r.info.name.clone(),
                    r.info.is_demo,
                    r.info.kubernetes_version.clone(),
                    r.info.connection_state,
                    r.info.last_contact_at,
                    r.info.last_error.clone(),
                )
            })
            .unwrap_or((
                context_id.as_str().to_string(),
                false,
                None,
                RequestState::Idle,
                None,
                None,
            ));

        let (nodes_total, nodes_ready) = if nodes_res.state.allows_numeric_count() {
            let list = nodes_res.data.as_deref().unwrap_or(&[]);
            (
                Some(list.len()),
                Some(
                    list.iter()
                        .filter(|n| n.status_label.starts_with("Ready"))
                        .count(),
                ),
            )
        } else {
            (None, None)
        };

        let (pods_total, pods_running, pods_succeeded, pods_failing, pods_pending) = if pods_res
            .state
            .allows_numeric_count()
        {
            let list = pods_res.data.as_deref().unwrap_or(&[]);
            (
                Some(list.len()),
                Some(
                    list.iter()
                        .filter(|p| p.status_label == "Running")
                        .count(),
                ),
                Some(
                    list.iter()
                        .filter(|p| p.status_label == "Succeeded")
                        .count(),
                ),
                Some(
                    list.iter()
                        .filter(|p| {
                            p.health == wackops_domain::HealthStatus::Danger
                                || p.status_label == "Failed"
                        })
                        .count(),
                ),
                Some(list.iter().filter(|p| p.status_label == "Pending").count()),
            )
        } else {
            (None, None, None, None, None)
        };

        let total_and_degraded = |read: &ScopedResponse<Vec<ResourceSummary>>| {
            if !read.state.allows_numeric_count() {
                return (None, None);
            }
            let list = read.data.as_deref().unwrap_or(&[]);
            let degraded = list.iter().filter(|w| {
                w.health != wackops_domain::HealthStatus::Healthy
                    && w.replicas_desired.unwrap_or(0) > 0
            });
            (Some(list.len()), Some(degraded.count()))
        };
        let (workloads_total, workloads_degraded) = total_and_degraded(&deps_res);
        let (statefulsets_total, statefulsets_degraded) = total_and_degraded(&sts_res);
        let (daemonsets_total, daemonsets_degraded) = total_and_degraded(&ds_res);
        let workloads_unread = [
            ("Deployments", deps_res.state),
            ("StatefulSets", sts_res.state),
            ("DaemonSets", ds_res.state),
            ("CronJobs", cj_res.state),
        ]
        .into_iter()
        .filter(|(_, state)| !is_current(*state))
        .map(|(kind, _)| kind.to_string())
        .collect();
        let cronjobs_total = cj_res
            .state
            .allows_numeric_count()
            .then(|| cj_res.data.as_deref().map_or(0, |v| v.len()));
        let primary_workloads_total = workloads_total.map(|d| {
            d + statefulsets_total.unwrap_or(0)
                + daemonsets_total.unwrap_or(0)
                + cronjobs_total.unwrap_or(0)
        });

        // One lost request does not make the cluster offline if there are Pods to show
        let overview_state = if !pods_res.state.allows_numeric_count()
            && [pods_res.state, nodes_res.state, deps_res.state].contains(&RequestState::Offline)
        {
            RequestState::Offline
        } else if pods_res.state == RequestState::Stale
            || nodes_res.state == RequestState::Stale
            || deps_res.state == RequestState::Stale
        {
            RequestState::Stale
        } else if pods_res.state.is_failure() {
            pods_res.state
        } else if deps_res.state.is_failure()
            && deps_res.state != RequestState::Offline
            && !nodes_res.state.allows_numeric_count()
        {
            deps_res.state
        } else if pods_res.state == RequestState::Live
            || nodes_res.state == RequestState::Live
            || deps_res.state == RequestState::Live
        {
            RequestState::Live
        } else {
            conn_state
        };

        let overview_error = pods_res
            .error
            .clone()
            .or(nodes_res.error.clone())
            .or(deps_res.error.clone())
            .or(ctx_err);

        let nodes_state = nodes_res.state;
        let workloads_state = deps_res.state;
        let verified_at = pods_res
            .last_success_at
            .or(nodes_res.last_success_at)
            .or(deps_res.last_success_at)
            .or(last_contact);

        let unread_devices = self
            .add_gpus_from_dra(context_id, slices, &mut nodes_res, &mut pods_res)
            .await;
        let mut gpus = {
            let (services, unread_services) = &ai_services;
            let nodes = nodes_res.data.as_deref();
            let pods = match (&pods_res.data, scope) {
                (Some(_), _) if !pods_res.state.allows_numeric_count() => PodsRead::Unread,
                (Some(pods), NamespaceScope::AllNamespaces) => PodsRead::AllNamespaces(pods),
                (Some(pods), NamespaceScope::Single { .. }) => PodsRead::Partial(pods),
                _ => PodsRead::Unread,
            };
            gpu_summary(
                nodes.filter(|_| nodes_res.state.allows_numeric_count()),
                pods,
                services,
                unread_services.is_empty(),
            )
        };
        if let Some(gpus) = gpus.as_mut().filter(|_| gpu::hides_claims(&unread_devices)) {
            gpus.waiting = gpus.waiting.filter(|waiting| waiting.pods > 0);
        }
        let (findings, unread) = find_incidents(
            &mut pods_res,
            nodes_res,
            deps_res,
            jobs_res,
            &events_res,
            GpuFindings {
                services: ai_services,
                unread_devices,
                faults: gpu_faults,
            },
        );
        let incidents_unread = unread.into_iter().map(|u| u.resource).collect();
        let events_state = events_res.state;
        let all_events = events_res.data.unwrap_or_default();
        let all_warning_events: Vec<EventSummary> = all_events
            .into_iter()
            .filter(|e| e.event_type == "Warning")
            .collect();

        let (incident_count, hygiene_count, top_incidents, top_hygiene_rules) =
            if let Some(findings) = findings {
                let active: Vec<IncidentFinding> = findings
                    .iter()
                    .filter(|f| f.category == FindingCategory::Incident)
                    .cloned()
                    .collect();
                let inc = active.len();
                let mut rule_counts: std::collections::BTreeMap<(String, String), usize> =
                    std::collections::BTreeMap::new();
                let mut hyg = 0usize;
                for f in findings
                    .iter()
                    .filter(|f| f.category == FindingCategory::Hygiene)
                {
                    hyg += 1;
                    let (rule_key, rule_title) = if f.id.contains(":no-mem-limit:") {
                        (
                            "no-mem-limit".to_string(),
                            "Container missing memory limit".to_string(),
                        )
                    } else if f.id.contains(":mutable-tag:") {
                        (
                            "mutable-tag".to_string(),
                            "Mutable container image tag".to_string(),
                        )
                    } else {
                        (f.title.clone(), f.title.clone())
                    };
                    *rule_counts.entry((rule_key, rule_title)).or_insert(0) += 1;
                }
                let mut top_rules: Vec<wackops_domain::HygieneRuleSummary> = rule_counts
                    .into_iter()
                    .map(|((rule_key, title), count)| wackops_domain::HygieneRuleSummary {
                        rule_key,
                        title,
                        count,
                    })
                    .collect();
                top_rules.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.title.cmp(&b.title)));
                top_rules.truncate(5);
                (
                    Some(inc),
                    Some(hyg),
                    active.into_iter().take(6).collect(),
                    top_rules,
                )
            } else {
                (None, None, Vec::new(), Vec::new())
            };

        let warning_events: Vec<EventSummary> = all_warning_events.into_iter().take(8).collect();

        let recent_activity = self
            .storage
            .list_activity(Some(context_id.as_str()), 8)
            .unwrap_or_default();

        HomeOverview {
            context_id: context_id.clone(),
            context_name: ctx_name,
            generation,
            is_demo,
            kubernetes_version: k8s_ver,
            connection_state: overview_state,
            last_contact_at: verified_at,
            error: if overview_state == RequestState::Live {
                None
            } else {
                overview_error
            },
            nodes_state,
            nodes_total,
            nodes_ready,
            pods_state: pods_res.state,
            pods_total,
            pods_running,
            pods_succeeded,
            pods_failing,
            pods_pending,
            workloads_state,
            workloads_total,
            workloads_degraded,
            primary_workloads_total,
            statefulsets_total,
            statefulsets_degraded,
            daemonsets_total,
            daemonsets_degraded,
            cronjobs_total,
            workloads_unread,
            events_state,
            warning_events,
            recent_activity,
            top_incidents,
            incidents_unread,
            top_hygiene_rules,
            incident_count,
            hygiene_count,
            gpus,
        }
    }

    pub async fn get_dependency_graph(
        &self,
        context_id: &ContextId,
        generation: Generation,
        scope: &NamespaceScope,
    ) -> ScopedResponse<DependencyGraph> {
        let start = Instant::now();
        let (
            r_nodes,
            r_deps,
            r_sts,
            r_ds,
            r_rs,
            r_jobs,
            r_cronjobs,
            r_pods,
            r_svcs,
            r_ings,
            r_cms,
            r_pvcs,
            r_sas,
        ) = tokio::join!(
            self.list_resources(
                context_id,
                generation,
                "nodes",
                Some("v1"),
                &NamespaceScope::ClusterScoped,
            ),
            self.list_resources(context_id, generation, "deployments", Some("apps/v1"), scope),
            self.list_resources(context_id, generation, "statefulsets", Some("apps/v1"), scope),
            self.list_resources(context_id, generation, "daemonsets", Some("apps/v1"), scope),
            self.list_resources(context_id, generation, "replicasets", Some("apps/v1"), scope),
            self.list_resources(context_id, generation, "jobs", Some("batch/v1"), scope),
            self.list_resources(context_id, generation, "cronjobs", Some("batch/v1"), scope),
            self.list_resources(context_id, generation, "pods", Some("v1"), scope),
            self.list_resources(context_id, generation, "services", Some("v1"), scope),
            self.list_resources(
                context_id,
                generation,
                "ingresses",
                Some("networking.k8s.io/v1"),
                scope,
            ),
            self.list_resources(context_id, generation, "configmaps", Some("v1"), scope),
            self.list_resources(
                context_id,
                generation,
                "persistentvolumeclaims",
                Some("v1"),
                scope,
            ),
            self.list_resources(context_id, generation, "serviceaccounts", Some("v1"), scope),
        );

        let mut all = Vec::new();
        let mut any_live = false;
        let mut unread = Vec::new();
        let mut first_failure: Option<(RequestState, ErrorDetail, Option<chrono::DateTime<Utc>>)> =
            None;

        for (kind, res) in [
            ("nodes", r_nodes),
            ("deployments", r_deps),
            ("statefulsets", r_sts),
            ("daemonsets", r_ds),
            ("replicasets", r_rs),
            ("jobs", r_jobs),
            ("cronjobs", r_cronjobs),
            ("pods", r_pods),
            ("services", r_svcs),
            ("ingresses", r_ings),
            ("configmaps", r_cms),
            ("persistentvolumeclaims", r_pvcs),
            ("serviceaccounts", r_sas),
        ] {
            if !is_current(res.state) {
                unread.push(UnreadSource {
                    resource: kind.into(),
                    error: res.error.clone().unwrap_or_else(unreadable_error),
                });
            }
            if res.state == RequestState::Live {
                any_live = true;
            } else if (res.state.is_failure() || res.state == RequestState::Stale)
                && first_failure.is_none()
            {
                first_failure = Some((
                    res.state,
                    res.error.unwrap_or_else(|| {
                        ErrorDetail::new(
                            "GRAPH_LOAD_ERROR",
                            "Failed to load dependency data",
                            None,
                            true,
                            None,
                        )
                    }),
                    res.last_success_at,
                ));
            }
            if let Some(items) = res.data {
                all.extend(items);
            }
        }

        if !any_live && let Some((st, err, last_ok)) = first_failure {
            return ScopedResponse::failure(
                context_id.clone(),
                generation,
                scope.clone(),
                st,
                err,
                None,
                last_ok,
                start.elapsed().as_millis() as u64,
            );
        }

        let graph = DependencyGraph {
            unread,
            ..build_dependency_graph(context_id.clone(), scope.clone(), &all)
        };
        ScopedResponse::live(
            context_id.clone(),
            generation,
            scope.clone(),
            graph,
            start.elapsed().as_millis() as u64,
        )
    }

    pub async fn get_incidents(
        &self,
        context_id: &ContextId,
        generation: Generation,
        scope: &NamespaceScope,
    ) -> ScopedResponse<IncidentReport> {
        let start = Instant::now();
        let (gpu_faults, mut nodes, mut pods, deps, jobs, events, services, slices) = tokio::join!(
            self.gpu_faults(context_id),
            self.list_resources(
                context_id,
                generation,
                "nodes",
                Some("v1"),
                &NamespaceScope::ClusterScoped,
            ),
            self.list_resources(context_id, generation, "pods", Some("v1"), scope),
            self.list_resources(
                context_id,
                generation,
                "deployments",
                Some("apps/v1"),
                scope,
            ),
            self.list_resources(context_id, generation, "jobs", Some("batch/v1"), scope),
            self.list_events_scoped(context_id, generation, scope),
            self.known_ai_services(context_id, scope),
            self.read_slices(context_id, None),
        );

        let unread_devices = self
            .add_gpus_from_dra(context_id, slices, &mut nodes, &mut pods)
            .await;
        let (findings, unread) = find_incidents(
            &mut pods,
            nodes,
            deps,
            jobs,
            &events,
            GpuFindings {
                services,
                unread_devices,
                faults: gpu_faults,
            },
        );
        let report = findings.map(|findings| IncidentReport { findings, unread });
        let duration_ms = start.elapsed().as_millis() as u64;
        match report {
            Some(report) if is_current(pods.state) => ScopedResponse::live(
                context_id.clone(),
                generation,
                scope.clone(),
                report,
                duration_ms,
            ),
            report => ScopedResponse::failure(
                context_id.clone(),
                generation,
                scope.clone(),
                pods.state,
                pods.error.unwrap_or_else(unreadable_error),
                report,
                pods.last_success_at,
                duration_ms,
            ),
        }
    }

    pub async fn search_command_palette(
        &self,
        context_id: Option<&ContextId>,
        scope: &NamespaceScope,
        query: &str,
        limit: usize,
    ) -> Vec<SearchResultItem> {
        let contexts: Vec<(ContextId, String)> = self
            .contexts
            .read()
            .await
            .values()
            .map(|r| (r.info.id.clone(), r.info.name.clone()))
            .collect();

        let (resources, namespaces, write_mode) = if let Some(cid) = context_id {
            if let Some(demo) = self.demo_clusters.read().await.get(cid).cloned() {
                let wm = self.get_write_mode(cid).await.enabled;
                (demo.resources, demo.namespaces, wm)
            } else {
                let map = self.contexts.read().await;
                if let Some(rt) = map.get(cid) {
                    let mut all = Vec::new();
                    let mut seen_uids = std::collections::HashSet::new();
                    for v in rt.cached_resources.values() {
                        for item in v {
                            if seen_uids.insert(item.resource_ref.uid.clone()) {
                                all.push(item.clone());
                            }
                        }
                    }
                    (all, rt.namespaces.clone(), rt.write_mode.enabled)
                } else {
                    (Vec::new(), Vec::new(), false)
                }
            }
        } else {
            (Vec::new(), Vec::new(), false)
        };

        search::search_palette(
            query,
            context_id,
            scope,
            write_mode,
            &resources,
            &namespaces,
            &contexts,
            limit.clamp(5, 60),
        )
    }

    pub fn list_activity(&self, context_id: Option<&str>, limit: usize) -> Vec<ActivityEntry> {
        self.storage
            .list_activity(context_id, limit)
            .unwrap_or_default()
    }

    pub fn list_projects(&self) -> Vec<ProjectDefinition> {
        self.storage.list_projects().unwrap_or_default()
    }

    pub fn save_project(&self, project: ProjectDefinition) -> Result<ProjectDefinition, String> {
        self.storage
            .upsert_project(&project)
            .map_err(|e| e.to_string())?;
        Ok(project)
    }

    pub fn delete_project(&self, id: &str) -> Result<(), String> {
        self.storage.delete_project(id).map_err(|e| e.to_string())
    }

    pub fn load_preferences(&self) -> UserPreferences {
        let mut prefs = self.storage.load_preferences().unwrap_or_default();
        prefs.zoom_percent = ((prefs.zoom_percent.clamp(80, 200) + 5) / 10) * 10;
        prefs
    }

    pub fn save_preferences(&self, mut prefs: UserPreferences) -> Result<UserPreferences, String> {
        prefs.zoom_percent = ((prefs.zoom_percent.clamp(80, 200) + 5) / 10) * 10;
        self.storage
            .save_preferences(&prefs)
            .map_err(|e| e.to_string())?;
        Ok(prefs)
    }

    pub async fn diagnostics_report(&self) -> DiagnosticsReport {
        let sources = self.kubeconfig_sources.read().await.clone();
        let active = self.contexts.read().await.len();
        let mut report = self
            .diagnostics
            .build_report(&self.app_version, sources, active);
        let ai_settings = self.get_ai_settings();
        let profiles = self.list_ai_profiles();
        let mut loopback = 0usize;
        let mut private = 0usize;
        let mut cloud = 0usize;
        for p in &profiles {
            match p.endpoint_class {
                wackops_domain::AiEndpointClass::Loopback => loopback += 1,
                wackops_domain::AiEndpointClass::PrivateNetwork => private += 1,
                wackops_domain::AiEndpointClass::PublicCloud => cloud += 1,
            }
        }
        report.ai_summary = Some(format!(
            "enabled={}, profiles={} (loopback={}, private={}, cloud={})",
            ai_settings.enabled,
            profiles.len(),
            loopback,
            private,
            cloud
        ));
        report
    }

    pub async fn export_diagnostics_bundle(
        &self,
        target_dir: Option<&Path>,
    ) -> Result<String, String> {
        let report = self.diagnostics_report().await;
        let out_dir = target_dir
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| self.diagnostics.paths().cache_dir.clone());
        let file = out_dir.join(format!(
            "wackops-diagnostics-{}.zip",
            Utc::now().format("%Y%m%d-%H%M%S")
        ));
        let path = self
            .diagnostics
            .export_zip(&file, &report)
            .map_err(|e| e.to_string())?;
        Ok(path.display().to_string())
    }

    async fn resolve_target_ref(&self, target: &ResourceRef) -> (ResourceRef, bool) {
        let mut resolved = target.clone();
        let mut namespaced = target.namespace.is_some();

        let map = self.contexts.read().await;
        let descs = map
            .get(&target.context_id)
            .map(|r| r.descriptors.as_slice())
            .unwrap_or(&[]);
        let fallback = standard_descriptors();
        let slice = if descs.is_empty() {
            fallback.as_slice()
        } else {
            descs
        };

        // 1. Exact match on (api_version, plural) when target has a real kind
        let exact = slice.iter().find(|d| {
            !target.api_version.is_empty()
                && !target.plural.is_empty()
                && target.kind != "Unknown"
                && d.api_version == target.api_version
                && d.plural == target.plural
        });

        // 2. Otherwise match authoritatively by kind, then by plural
        let matched = exact
            .or_else(|| {
                slice.iter().find(|d| {
                    !target.kind.is_empty() && target.kind != "Unknown" && d.kind == target.kind
                })
            })
            .or_else(|| {
                slice
                    .iter()
                    .find(|d| !target.plural.is_empty() && d.plural == target.plural)
            });

        if let Some(desc) = matched {
            resolved.api_version = desc.api_version.clone();
            resolved.kind = desc.kind.clone();
            resolved.plural = desc.plural.clone();
            namespaced = desc.namespaced;
        }
        (resolved, namespaced)
    }

    pub async fn shutdown(&self) {
        for (_, s) in self.log_streams.write().await.drain() {
            s.cancel.cancel();
        }
        self.cancel_all_ai().await;
        for (_, pf) in self.port_forwards.write().await.drain() {
            pf.cancel.cancel();
        }
        self.pending_previews.write().await.clear();
    }
}

/// Carries one local connection to the pod until either side closes it or `cancel` fires.
async fn forward_connection(
    pods: &Api<Pod>,
    pod_name: &str,
    remote_port: u16,
    mut local: TcpStream,
    cancel: &CancellationToken,
) -> Result<(), KubeError> {
    let ports = [remote_port];
    let open = tokio::time::timeout(STREAM_OPEN_TIMEOUT, pods.portforward(pod_name, &ports));
    let mut forward = tokio::select! {
        _ = cancel.cancelled() => return Ok(()),
        opened = open => opened
            .map_err(|_| KubeError::Timeout("port-forward did not open".into()))?
            .map_err(KubeError::from_kube)?,
    };
    let Some(mut upstream) = forward.take_stream(remote_port) else {
        return Ok(());
    };
    tokio::select! {
        _ = cancel.cancelled() => forward.abort(),
        _ = tokio::io::copy_bidirectional(&mut local, &mut upstream) => {
            // `join` waits for the tunnel to close, which needs our end dropped first
            drop(upstream);
            let _ = forward.join().await;
        }
    }
    Ok(())
}

fn unreadable_error() -> ErrorDetail {
    ErrorDetail::new(
        "INCIDENTS_ERROR",
        "Unable to analyze cluster state",
        None,
        true,
        None,
    )
}

/// Whether the latest read succeeded. Stale data comes from an earlier one.
fn is_current(state: RequestState) -> bool {
    matches!(state, RequestState::Live | RequestState::Refreshing)
}

/// What the incidents need to know about GPUs, besides the Pods and Nodes.
#[derive(Default)]
struct GpuFindings {
    /// The AI services, and the kinds of them that could not be read.
    services: (Vec<ResourceSummary>, Vec<UnreadSource>),
    unread_devices: Vec<UnreadSource>,
    faults: Vec<IncidentFinding>,
}

/// The incident findings, or `None` without any Pods, and the resources whose latest read failed.
/// Items cached from an earlier read are still analyzed.
fn find_incidents(
    pods: &mut ScopedResponse<Vec<ResourceSummary>>,
    nodes: ScopedResponse<Vec<ResourceSummary>>,
    deployments: ScopedResponse<Vec<ResourceSummary>>,
    jobs: ScopedResponse<Vec<ResourceSummary>>,
    events: &ScopedResponse<Vec<EventSummary>>,
    gpus: GpuFindings,
) -> (Option<Vec<IncidentFinding>>, Vec<UnreadSource>) {
    let (ai_services, unread_services) = gpus.services;
    let (unread_devices, mut gpu_faults) = (gpus.unread_devices, gpus.faults);
    let device_kinds: Vec<_> = unread_devices.iter().map(|u| u.resource.clone()).collect();
    let unread = [
        ("Pods", pods.state, &pods.error),
        ("Nodes", nodes.state, &nodes.error),
        ("Deployments", deployments.state, &deployments.error),
        ("Jobs", jobs.state, &jobs.error),
        ("Events", events.state, &events.error),
    ]
    .into_iter()
    .filter(|(_, state, _)| !is_current(*state))
    .map(|(resource, _, error)| UnreadSource {
        resource: resource.into(),
        error: error.clone().unwrap_or_else(unreadable_error),
    })
    .chain(unread_services)
    .chain(unread_devices)
    .collect();
    let complete_kinds: Vec<(&str, &str)> = [
        (("", "Pod"), pods.state),
        (("", "Node"), nodes.state),
        (("apps", "Deployment"), deployments.state),
        (("batch", "Job"), jobs.state),
    ]
    .into_iter()
    .filter(|(_, state)| is_current(*state))
    .map(|(kind, _)| kind)
    .collect();
    let is_outdated = !is_current(pods.state) || (nodes.data.is_some() && !is_current(nodes.state));
    let in_all_namespaces = pods.scope == NamespaceScope::AllNamespaces;
    let findings = pods.data.take().map(|mut all| {
        let pod_count = all.len();
        let node_list = nodes.data.clone();
        for other in [nodes, deployments, jobs] {
            all.extend(other.data.unwrap_or_default());
        }
        let found = analyze_incidents(
            &all,
            events.data.as_deref().unwrap_or_default(),
            &complete_kinds,
        );
        for fault in &mut gpu_faults {
            let is_node = |r: &&ResourceSummary| {
                r.resource_ref.kind == "Node" && r.resource_ref.name == fault.target.name
            };
            if let Some(node) = all.iter().find(is_node) {
                fault.target = node.resource_ref.clone();
            }
        }
        let pod_list = &all[..pod_count];
        let pods = if is_outdated {
            PodsRead::Outdated(pod_list)
        } else if in_all_namespaces {
            PodsRead::AllNamespaces(pod_list)
        } else {
            PodsRead::Partial(pod_list)
        };
        let found = add_gpu_incidents(
            found,
            node_list.as_deref(),
            pods,
            &ai_services,
            &device_kinds,
        );
        let mut findings: Vec<_> = gpu_faults.into_iter().chain(found).collect();
        findings.sort_by_key(|f| f.severity);
        findings
    });
    (findings, unread)
}

fn mutation_payload_hash(req: &MutationRequest) -> String {
    let mut hasher = Sha256::new();
    let canonical = serde_json::json!({
        "contextId": req.context_id,
        "target": {
            "apiVersion": req.target.api_version,
            "kind": req.target.kind,
            "plural": req.target.plural,
            "namespace": req.target.namespace,
            "name": req.target.name,
        },
        "mutationKind": req.mutation_kind,
        "desiredReplicas": req.desired_replicas,
        "yamlContent": req.yaml_content,
        "configMapData": req.config_map_data,
        "targetRevision": req.target_revision,
    });
    let bytes = serde_json::to_vec(&canonical).unwrap_or_default();
    hasher.update(&bytes);
    let digest = hasher.finalize();
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

fn format_mutation_action_name(kind: MutationKind) -> &'static str {
    match kind {
        MutationKind::Scale => "Scale",
        MutationKind::Restart => "Restart",
        MutationKind::Delete => "Delete",
        MutationKind::ApplyYaml => "Apply YAML",
        MutationKind::PatchYaml => "Change with YAML",
        MutationKind::CreateYaml => "Create YAML",
        MutationKind::PatchConfigMap => "Update ConfigMap",
        MutationKind::RolloutUndo => "Rollout Undo",
        MutationKind::SuspendCronJob => "Suspend CronJob",
        MutationKind::ResumeCronJob => "Resume CronJob",
    }
}

fn format_mutation_summary(req: &MutationRequest) -> String {
    let base = match req.mutation_kind {
        MutationKind::Scale => format!(
            "Scale {} '{}' to {} replicas",
            req.target.kind,
            req.target.name,
            req.desired_replicas.unwrap_or(1).max(0)
        ),
        MutationKind::Restart => format!("Rollout restart {} '{}'", req.target.kind, req.target.name),
        MutationKind::Delete => format!("Delete {} '{}'", req.target.kind, req.target.name),
        MutationKind::PatchConfigMap => {
            let count = req.config_map_data.as_ref().map(|m| m.len()).unwrap_or(0);
            format!("Update ConfigMap '{}' ({count} keys)", req.target.name)
        }
        MutationKind::ApplyYaml => {
            format!("Apply YAML to {} '{}'", req.target.kind, req.target.name)
        }
        MutationKind::PatchYaml => {
            format!("Change {} '{}' with YAML", req.target.kind, req.target.name)
        }
        MutationKind::CreateYaml => {
            format!("Create {} '{}' from YAML", req.target.kind, req.target.name)
        }
        MutationKind::SuspendCronJob => format!("Suspend CronJob '{}'", req.target.name),
        MutationKind::ResumeCronJob => format!("Resume CronJob '{}'", req.target.name),
        MutationKind::RolloutUndo => {
            format!("Rollout undo {} '{}'", req.target.kind, req.target.name)
        }
    };
    if let Some(ref attr) = req.ai_attribution
        && !attr.trim().is_empty()
    {
        format!("{base} [AI-drafted, human-approved; {}]", attr.trim())
    } else {
        base
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use wackops_kube::kubeconfig::load_kubeconfig_from_file;

    #[tokio::test]
    async fn demo_workloads_have_the_pods_that_they_count() {
        let engine = WackOpsEngine::new_for_test();
        engine.enable_demo_mode().await;
        let demos = engine.demo_clusters.read().await;
        let resources = &demos[&ContextId::new(DEMO_CTX_PRIMARY)].resources;
        let of_kind = |kind: &'static str| {
            let all = resources.iter();
            all.filter(move |r| r.resource_ref.kind == kind)
        };
        for name in ["checkout-api", "ledger-worker"] {
            let mut deployments = of_kind("Deployment");
            let deployment = deployments.find(|r| r.resource_ref.name == name).unwrap();
            let pods: Vec<_> = of_kind("Pod")
                .filter(|pod| pod.labels.get("app").is_some_and(|app| app == name))
                .collect();
            let ready = pods.iter().filter(|pod| pod.replicas_ready == Some(1));
            assert_eq!(
                deployment.replicas_desired,
                Some(pods.len() as i32),
                "{name}"
            );
            assert_eq!(
                deployment.replicas_ready,
                Some(ready.count() as i32),
                "{name}"
            );
            let label = match deployment.replicas_ready {
                Some(0) => "Unavailable",
                _ => "Healthy",
            };
            assert_eq!(deployment.status_label, label, "{name}");
        }
    }

    #[tokio::test]
    async fn gives_a_patch_for_git_in_read_only_mode() {
        let engine = WackOpsEngine::new_for_test();
        engine.enable_demo_mode().await;
        let context_id = ContextId::new(DEMO_CTX_PRIMARY);
        engine.select_context(context_id.clone()).await;
        let target = {
            let demos = engine.demo_clusters.read().await;
            let found = demos[&context_id].resources.iter().find(|r| {
                r.resource_ref.kind == "Deployment" && r.resource_ref.name == "checkout-api"
            });
            found.unwrap().resource_ref.clone()
        };
        let request = MutationRequest {
            context_id: context_id.clone(),
            target,
            mutation_kind: MutationKind::Scale,
            desired_replicas: Some(4),
            yaml_content: None,
            config_map_data: None,
            target_revision: None,
            preview_id: None,
            ai_attribution: None,
        };
        let preview = engine.preview_action(request).await.unwrap();
        assert!(!preview.can_execute);
        let owner = preview.gitops_owner.unwrap();
        assert_eq!(
            (owner.tool.as_str(), owner.app.as_deref()),
            ("Argo CD", Some("payments"))
        );

        let patch = preview.git_patch.unwrap();
        let ops: serde_json::Value = serde_json::from_str(&patch.json_patch).unwrap();
        assert_eq!(
            ops,
            serde_json::json!([{ "op": "add", "path": "/spec/replicas", "value": 4 }])
        );
        assert!(
            patch.description.contains("/spec/replicas: 2 -> 4"),
            "{}",
            patch.description
        );
    }

    pub(crate) async fn read_complete_http_request(
        socket: &mut tokio::net::TcpStream,
    ) -> Option<String> {
        use tokio::io::AsyncReadExt;
        let mut raw = Vec::new();
        loop {
            if socket.read_buf(&mut raw).await.unwrap_or(0) == 0 {
                return None;
            }
            if let Some(header_end) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                let header_text = String::from_utf8_lossy(&raw[..header_end]);
                let content_len = header_text
                    .lines()
                    .find_map(|line| {
                        let (name, val) = line.split_once(':')?;
                        name.eq_ignore_ascii_case("content-length")
                            .then(|| val.trim().parse::<usize>().ok())
                            .flatten()
                    })
                    .unwrap_or(0);
                if raw.len().saturating_sub(header_end + 4) >= content_len {
                    return Some(String::from_utf8_lossy(&raw).into_owned());
                }
            }
        }
    }

    /// Waits until the client is done. Windows resets the connection if something is still unread.
    pub(crate) async fn finish_http_response(socket: &mut tokio::net::TcpStream, response: &str) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let _ = socket.write_all(response.as_bytes()).await;
        let _ = socket.shutdown().await;
        let mut drain = [0u8; 256];
        while socket.read(&mut drain).await.unwrap_or(0) > 0 {}
    }

    /// An API server with the Deployment `api`, which has no `spec.replicas`. It answers every
    /// write with the error `code` and `message`.
    async fn serve_deployment_and_reject(
        listener: TcpListener,
        may_write: bool,
        code: u16,
        message: &'static str,
    ) {
        while let Ok((mut socket, _)) = listener.accept().await {
            tokio::spawn(async move {
                let Some(request) = read_complete_http_request(&mut socket).await else {
                    return;
                };
                let (status, body) = match request.split(' ').next() {
                    Some("POST") => (
                        "201 Created".to_string(),
                        serde_json::json!({
                            "apiVersion": "authorization.k8s.io/v1", "kind": "SelfSubjectAccessReview",
                            "metadata": {}, "spec": {}, "status": { "allowed": may_write }
                        }),
                    ),
                    Some("PATCH") => (
                        format!("{code} Error"),
                        serde_json::json!({
                            "apiVersion": "v1", "kind": "Status", "metadata": {}, "status": "Failure",
                            "reason": "", "message": message, "code": code
                        }),
                    ),
                    _ => (
                        "200 OK".to_string(),
                        serde_json::json!({
                            "apiVersion": "apps/v1", "kind": "Deployment",
                            "metadata": { "name": "api", "namespace": "shop", "uid": "u", "resourceVersion": "1" },
                            "spec": {}
                        }),
                    ),
                };
                let body = body.to_string();
                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                finish_http_response(&mut socket, &response).await;
            });
        }
    }

    async fn preview_scale(
        replicas: i32,
        may_write: bool,
        code: u16,
        message: &'static str,
    ) -> ActionPreview {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(serve_deployment_and_reject(
            listener, may_write, code, message,
        ));
        let engine = WackOpsEngine::new_for_test();
        let context_id = ContextId::new("prod");
        engine.apply_kubeconfigs(prod_kubeconfig(&url)).await;
        engine.select_context(context_id.clone()).await;
        let request = MutationRequest {
            context_id: context_id.clone(),
            target: ResourceRef {
                context_id,
                api_version: "apps/v1".into(),
                kind: "Deployment".into(),
                plural: "deployments".into(),
                namespace: Some("shop".into()),
                name: "api".into(),
                uid: "u".into(),
                resource_version: None,
            },
            mutation_kind: MutationKind::Scale,
            desired_replicas: Some(replicas),
            yaml_content: None,
            config_map_data: None,
            target_revision: None,
            preview_id: None,
            ai_attribution: None,
        };
        engine.preview_action(request).await.unwrap()
    }

    #[tokio::test]
    async fn gives_no_patch_for_git_if_nothing_changes() {
        let preview = preview_scale(1, true, 422, "").await;
        assert!(preview.is_noop);
        assert_eq!(preview.git_patch, None);
    }

    #[tokio::test]
    async fn the_patch_for_git_says_if_the_cluster_rejected_the_change() {
        for (may_write, code, message, rejected) in [
            (true, 422, "Deployment is invalid: field is immutable", true),
            (
                true,
                400,
                "admission webhook \"a\" denied the request",
                true,
            ),
            (true, 403, "exceeded quota: a", true),
            (
                true,
                500,
                "failed to create typed patch object: field not declared in schema",
                true,
            ),
            // These say nothing about the change
            (false, 403, "cannot patch resource", false),
            (
                true,
                400,
                "admission webhook \"a\" does not support dry run",
                false,
            ),
            (true, 409, "Apply failed with 1 conflict", false),
            (true, 500, "etcdserver: leader changed", false),
        ] {
            let preview = preview_scale(3, may_write, code, message).await;
            assert!(!preview.dry_run_passed);
            assert!(preview.dry_run_message.contains(message), "{preview:?}");
            let patch = preview.git_patch.unwrap();
            let warns = |text: &String| text.contains("rejected this change");
            assert_eq!(patch.notes.iter().any(warns), rejected, "{code} {message}");
            assert_eq!(warns(&patch.description), rejected, "{code} {message}");
            // The reason can contain values of the object
            assert!(!format!("{patch:?}").contains(message), "{patch:?}");
        }
    }

    #[tokio::test]
    async fn demo_cron_jobs_can_be_suspended_and_resumed() {
        let engine = WackOpsEngine::new_for_test();
        engine.enable_demo_mode().await;
        let context_id = ContextId::new(DEMO_CTX_PRIMARY);
        engine.select_context(context_id.clone()).await;
        engine.set_write_mode(context_id.clone(), true, None).await;
        let target = {
            let demos = engine.demo_clusters.read().await;
            let mut all = demos[&context_id].resources.iter();
            let found = all.find(|r| r.resource_ref.kind == "CronJob");
            found.unwrap().resource_ref.clone()
        };
        let request = |mutation_kind| MutationRequest {
            context_id: context_id.clone(),
            target: target.clone(),
            mutation_kind,
            desired_replicas: None,
            yaml_content: None,
            config_map_data: None,
            target_revision: None,
            preview_id: None,
            ai_attribution: None,
        };
        let resume = engine.preview_action(request(MutationKind::ResumeCronJob));
        let resume = resume.await.unwrap();
        assert!(resume.is_noop);
        assert_eq!(resume.git_patch, None);

        let mut suspend = request(MutationKind::SuspendCronJob);
        let preview = engine.preview_action(suspend.clone()).await.unwrap();
        let ops: serde_json::Value =
            serde_json::from_str(&preview.git_patch.unwrap().json_patch).unwrap();
        assert_eq!(
            ops,
            serde_json::json!([{ "op": "add", "path": "/spec/suspend", "value": true }])
        );
        suspend.preview_id = Some(preview.preview_id);
        assert!(engine.execute_action(suspend.clone(), None).await.succeeded);
        suspend.preview_id = None;
        let again = engine.preview_action(suspend).await.unwrap();
        assert!(again.is_noop);
        assert_eq!(again.git_patch, None);
    }

    #[tokio::test]
    async fn shows_what_a_previewed_change_affects() {
        use wackops_domain::SimulatedChange;
        let engine = WackOpsEngine::new_for_test();
        engine.enable_demo_mode().await;
        let context_id = ContextId::new(DEMO_CTX_PRIMARY);
        engine.select_context(context_id.clone()).await;
        let target = {
            let demos = engine.demo_clusters.read().await;
            let found = demos[&context_id].resources.iter().find(|r| {
                r.resource_ref.kind == "Deployment" && r.resource_ref.name == "checkout-api"
            });
            found.unwrap().resource_ref.clone()
        };
        for demo in engine.demo_clusters.read().await.values() {
            let mut owned = demo.resources.iter().filter(|r| !r.owner_refs.is_empty());
            let missing = owned.find(|r| r.relations.controller.is_none());
            assert!(missing.is_none(), "{missing:?}");
        }
        let mut request = MutationRequest {
            context_id,
            target,
            mutation_kind: MutationKind::Scale,
            desired_replicas: Some(0),
            yaml_content: None,
            config_map_data: None,
            target_revision: None,
            preview_id: None,
            ai_attribution: None,
        };
        let preview = engine.preview_action(request.clone()).await.unwrap();
        let radius = engine.get_blast_radius(&preview.preview_id).await.unwrap();
        let radius = radius.unwrap();
        assert!(radius.facts[0].starts_with("Stops"), "{radius:?}");
        for kind in ["Service", "Ingress"] {
            let mut affected = radius.affected.iter();
            assert!(
                affected.any(|a| a.resource.kind == kind && a.is_loss),
                "{radius:?}"
            );
        }
        assert!(radius.unread.is_empty(), "{radius:?}");
        let (scaled, radius_at_zero) = (request.clone(), radius);

        for (kind, name) in [
            ("ConfigMap", "checkout-config"),
            ("Secret", "checkout-signing"),
        ] {
            let mut delete = request.clone();
            delete.mutation_kind = MutationKind::Delete;
            delete.target.api_version = "v1".into();
            delete.target.kind = kind.into();
            delete.target.plural = format!("{}s", kind.to_lowercase());
            delete.target.name = name.into();
            delete.target.uid = format!("demo-{name}");
            let preview = engine.preview_action(delete).await.unwrap();
            let radius = engine.get_blast_radius(&preview.preview_id).await.unwrap();
            let affected = radius.unwrap().affected;
            assert!(affected.iter().any(|a| a.is_loss), "{kind}: {affected:?}");
        }

        request.desired_replicas = Some(2);
        let preview = engine.preview_action(request).await.unwrap();
        assert!(preview.is_noop);
        let radius = engine.get_blast_radius(&preview.preview_id).await;
        assert_eq!(radius.unwrap(), None);
        assert!(engine.get_blast_radius("gone").await.is_err());

        // The same without a preview
        let workload = scaled.target;
        let stopped = engine.simulate_change(&workload, SimulatedChange::ScaleToZero);
        assert_eq!(stopped.await.unwrap(), Some(radius_at_zero));
        let restarted = engine.simulate_change(&workload, SimulatedChange::Restart);
        let restarted = restarted.await.unwrap().unwrap();
        assert!(restarted.facts[0].contains("eplace"), "{restarted:?}");
        let deleted = engine.simulate_change(&workload, SimulatedChange::Delete);
        let deleted = deleted.await.unwrap().unwrap().affected;
        assert!(deleted.iter().any(|a| a.effect == "Is deleted too."));
        let mut gone = workload.clone();
        gone.name = "gone".into();
        let error = engine.simulate_change(&gone, SimulatedChange::Delete).await;
        assert!(error.unwrap_err().message.contains("no longer exists"));
        let mut pod = workload;
        pod.kind = "Pod".into();
        for change in [SimulatedChange::Restart, SimulatedChange::ScaleToZero] {
            let error = engine.simulate_change(&pod, change).await.unwrap_err();
            assert!(error.message.contains("cannot be changed"), "{error:?}");
        }
    }

    #[tokio::test]
    async fn says_which_kinds_it_could_not_read() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(serve_pod_and_deny(listener, &["/services"], Arc::default()));
        let engine = WackOpsEngine::new_for_test();
        let context_id = ContextId::new("prod");
        engine.apply_kubeconfigs(prod_kubeconfig(&url)).await;
        engine.select_context(context_id.clone()).await;
        let request = MutationRequest {
            context_id: context_id.clone(),
            target: ResourceRef {
                context_id,
                api_version: "v1".into(),
                kind: "Pod".into(),
                plural: "pods".into(),
                namespace: Some("default".into()),
                name: "api-0".into(),
                uid: "u-pod".into(),
                resource_version: None,
            },
            mutation_kind: MutationKind::Delete,
            desired_replicas: None,
            yaml_content: None,
            config_map_data: None,
            target_revision: None,
            preview_id: None,
            ai_attribution: None,
        };
        let preview = engine.preview_action(request).await.unwrap();
        let radius = engine.get_blast_radius(&preview.preview_id).await.unwrap();
        let radius = radius.unwrap();
        assert_eq!(radius.facts, ["Stops 1 Pod."]);
        assert_eq!(radius.namespace.as_deref(), Some("default"));
        // This server does not tell which APIs it has
        let unknown = [
            "HTTPRoutes",
            "GRPCRoutes",
            "HorizontalPodAutoscalers",
            "ScaledObjects",
        ];
        assert_eq!(radius.unread, [&["Services"], &unknown[..]].concat());
        let contexts = engine.contexts.read().await;
        assert!(contexts.values().all(|c| c.cached_resources.is_empty()));
    }

    /// What loading a kubeconfig file gives when its only context, "prod", points at `server`.
    pub(crate) fn prod_kubeconfig(server: &str) -> Result<LoadedKubeconfigs, KubeError> {
        let file = std::env::temp_dir().join(format!("wackops-test-{}.yaml", Uuid::new_v4()));
        let yaml = format!(
            "{{apiVersion: v1, kind: Config, current-context: prod, \
             clusters: [{{name: c, cluster: {{server: '{server}'}}}}], \
             contexts: [{{name: prod, context: {{cluster: c, user: u}}}}], \
             users: [{{name: u, user: {{}}}}]}}"
        );
        std::fs::write(&file, yaml).unwrap();
        let loaded = load_kubeconfig_from_file(&file);
        std::fs::remove_file(&file).unwrap();
        loaded
    }

    #[tokio::test]
    async fn reload_never_splits_a_connected_context_between_two_clusters() {
        let first = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let second = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let first_url = format!("http://{}", first.local_addr().unwrap());
        let second_url = format!("http://{}", second.local_addr().unwrap());
        let prod = ContextId::new("prod");

        let connected = WackOpsEngine::new_for_test();
        connected
            .apply_kubeconfigs(prod_kubeconfig(&first_url))
            .await;
        connected.get_or_build_client(&prod).await.unwrap();
        let unused = WackOpsEngine::new_for_test();
        unused.apply_kubeconfigs(prod_kubeconfig(&first_url)).await;

        for (engine, url, listener) in [
            (&connected, &first_url, &first),
            (&unused, &second_url, &second),
        ] {
            engine.apply_kubeconfigs(prod_kubeconfig(&second_url)).await;
            assert_eq!(&engine.list_contexts().await[0].server, url);
            for client_use in [ClientUse::Writes, ClientUse::Streams] {
                let client = engine.client_for(&prod, client_use).await.unwrap();
                let request = tokio::spawn(async move { client.apiserver_version().await });
                let reached = tokio::time::timeout(Duration::from_secs(5), listener.accept()).await;
                assert!(reached.is_ok(), "expected a connection to {url}");
                request.abort();
            }
        }
    }

    #[tokio::test]
    async fn multi_context_isolation_and_write_mode_reset_on_switch() {
        let engine = WackOpsEngine::new_for_test();
        engine.enable_demo_mode().await;

        let ctx_a = ContextId::new(DEMO_CTX_PRIMARY);
        let ctx_b = ContextId::new(DEMO_CTX_RESTRICTED);

        let (gen1, _, wm1) = engine.select_context(ctx_a.clone()).await;
        assert!(!wm1.enabled);

        let wm_on = engine
            .set_write_mode(ctx_a.clone(), true, Some("test".into()))
            .await;
        assert!(wm_on.enabled);

        let pods_a = engine
            .list_resources(
                &ctx_a,
                gen1,
                "pods",
                Some("v1"),
                &NamespaceScope::Single {
                    namespace: "default".into(),
                },
            )
            .await;
        assert_eq!(pods_a.state, RequestState::Live);
        let pod_a = &pods_a.data.unwrap()[0];
        assert_eq!(
            pod_a.labels.get("cluster-tag").map(String::as_str),
            Some("primary")
        );

        // Switch to context B -> generation bumps and ctx_a Write Mode resets to Read-Only!
        let (gen2, _, wm2) = engine.select_context(ctx_b.clone()).await;
        assert!(gen2 > gen1);
        assert!(!wm2.enabled);
        assert!(!engine.get_write_mode(&ctx_a).await.enabled);

        let pods_b = engine
            .list_resources(
                &ctx_b,
                gen2,
                "pods",
                Some("v1"),
                &NamespaceScope::Single {
                    namespace: "default".into(),
                },
            )
            .await;
        assert_eq!(pods_b.state, RequestState::Live);
        let pod_b = &pods_b.data.unwrap()[0];
        assert_eq!(
            pod_b.labels.get("cluster-tag").map(String::as_str),
            Some("restricted")
        );
        assert_eq!(pod_b.resource_ref.context_id, ctx_b);
    }

    #[tokio::test]
    async fn offline_never_shows_zero_as_healthy_empty() {
        let engine = WackOpsEngine::new_for_test();
        engine.enable_demo_mode().await;
        let ctx_a = ContextId::new(DEMO_CTX_PRIMARY);
        let (cur_gen, _, _) = engine.select_context(ctx_a.clone()).await;
        engine.set_demo_offline(&ctx_a, true).await.unwrap();

        let sync = engine.sync_context(&ctx_a).await;
        assert_eq!(sync.state, RequestState::Offline);
        assert!(sync.error.is_some());

        let overview = engine
            .build_home_overview(&ctx_a, cur_gen, &NamespaceScope::AllNamespaces)
            .await;
        assert_eq!(overview.pods_state, RequestState::Offline);
        assert_eq!(overview.pods_total, None);
        assert_eq!(overview.nodes_total, None);
    }

    #[tokio::test]
    async fn rbac_forbidden_differs_from_read_only_and_helm_never_returns_false_zero() {
        let engine = WackOpsEngine::new_for_test();
        engine.enable_demo_mode().await;
        let ctx_restricted = ContextId::new(DEMO_CTX_RESTRICTED);
        let (cur_gen, _, _) = engine.select_context(ctx_restricted.clone()).await;

        let helm = engine
            .list_helm_scoped(&ctx_restricted, cur_gen, &NamespaceScope::AllNamespaces)
            .await;
        assert_eq!(helm.state, RequestState::Unauthorized);
        assert!(helm.data.is_none());

        let pods = engine
            .list_resources(
                &ctx_restricted,
                cur_gen,
                "deployments",
                Some("apps/v1"),
                &NamespaceScope::Single {
                    namespace: "payments".into(),
                },
            )
            .await;
        let dep = pods
            .data
            .unwrap()
            .into_iter()
            .find(|d| d.resource_ref.name == "checkout-api")
            .unwrap();

        // 1. Read-only mode -> blocked by Read-Only guardrail
        let preview_ro = engine
            .preview_action(MutationRequest {
                context_id: ctx_restricted.clone(),
                target: dep.resource_ref.clone(),
                mutation_kind: MutationKind::Scale,
                desired_replicas: Some(4),
                yaml_content: None,
                config_map_data: None,
                target_revision: None,
                preview_id: None,
                ai_attribution: None,
            })
            .await
            .unwrap();
        assert!(!preview_ro.can_execute);
        assert!(preview_ro.blocked_reason.unwrap().contains("Read-Only"));

        // 2. Write mode ON + restricted RBAC -> blocked by RBAC 403
        engine
            .set_write_mode(ctx_restricted.clone(), true, None)
            .await;
        let preview_rbac = engine
            .preview_action(MutationRequest {
                context_id: ctx_restricted.clone(),
                target: dep.resource_ref.clone(),
                mutation_kind: MutationKind::Scale,
                desired_replicas: Some(4),
                yaml_content: None,
                config_map_data: None,
                target_revision: None,
                preview_id: None,
                ai_attribution: None,
            })
            .await
            .unwrap();
        assert!(!preview_rbac.can_execute);
        assert!(preview_rbac.blocked_reason.unwrap().contains("RBAC denied"));
    }

    #[tokio::test]
    async fn guarded_scale_preview_noop_execute_and_activity_audit() {
        let engine = WackOpsEngine::new_for_test();
        engine.enable_demo_mode().await;
        let ctx_a = ContextId::new(DEMO_CTX_PRIMARY);
        let (cur_gen, _, _) = engine.select_context(ctx_a.clone()).await;

        let deps = engine
            .list_resources(
                &ctx_a,
                cur_gen,
                "deployments",
                Some("apps/v1"),
                &NamespaceScope::Single {
                    namespace: "payments".into(),
                },
            )
            .await
            .data
            .unwrap();
        let dep = deps
            .into_iter()
            .find(|d| d.resource_ref.name == "checkout-api")
            .unwrap();
        assert_eq!(dep.replicas_desired, Some(2));

        engine.set_write_mode(ctx_a.clone(), true, None).await;

        // No-op 2 -> 2 is blocked
        let noop = engine
            .preview_action(MutationRequest {
                context_id: ctx_a.clone(),
                target: dep.resource_ref.clone(),
                mutation_kind: MutationKind::Scale,
                desired_replicas: Some(2),
                yaml_content: None,
                config_map_data: None,
                target_revision: None,
                preview_id: None,
                ai_attribution: None,
            })
            .await
            .unwrap();
        assert!(noop.is_noop);
        assert!(!noop.can_execute);
        assert_eq!(noop.git_patch, None);

        // Real scale 2 -> 4 succeeds and writes Session Activity
        let mut req = MutationRequest {
            context_id: ctx_a.clone(),
            target: dep.resource_ref.clone(),
            mutation_kind: MutationKind::Scale,
            desired_replicas: Some(4),
            yaml_content: None,
            config_map_data: None,
            target_revision: None,
            preview_id: None,
            ai_attribution: None,
        };
        let preview = engine.preview_action(req.clone()).await.unwrap();
        assert!(preview.can_execute);
        req.preview_id = Some(preview.preview_id);
        let exec = engine.execute_action(req, None).await;
        assert!(exec.succeeded);

        let activity = engine.list_activity(Some(ctx_a.as_str()), 10);
        assert_eq!(activity.len(), 1);
        assert_eq!(activity[0].outcome, "succeeded");
        assert_eq!(activity[0].name, "checkout-api");
        assert_eq!(activity[0].summary, "Scale Deployment 'checkout-api' to 4 replicas");
        assert!(!activity[0].summary.contains("Some("));
        assert_eq!(activity[0].correlation_id, exec.correlation_id);
    }

    /// A Deployment at version 7 with UID live-uid. Its API rejects writes that do not name them,
    /// or answers every write with 503 if `overloaded`. It also rejects a delete that would leave
    /// the Pods of a Job behind, which is the default of Kubernetes. Returns its address and a
    /// write counter.
    async fn serve_deployment(overloaded: bool) -> (String, Arc<AtomicUsize>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let writes = Arc::new(AtomicUsize::new(0));
        tokio::spawn(answer_deployment_requests(
            listener,
            overloaded,
            writes.clone(),
        ));
        (url, writes)
    }

    async fn answer_deployment_requests(
        listener: TcpListener,
        overloaded: bool,
        writes: Arc<AtomicUsize>,
    ) {
        while let Ok((mut socket, _)) = listener.accept().await {
            let writes = writes.clone();
            tokio::spawn(async move {
                let Some(request) = read_complete_http_request(&mut socket).await else {
                    return;
                };
                let deletes_dependents = request.contains(r#""propagationPolicy":"Background""#);
                let (is_write, is_accepted) = match request.split(' ').next() {
                    Some("DELETE") if !deletes_dependents => (false, false),
                    _ if request.contains("dryRun") => (false, true),
                    Some("PATCH") => (true, request.contains(r#""resourceVersion":"7""#)),
                    Some("DELETE") => (true, request.contains(r#""uid":"live-uid""#)),
                    _ => (false, true),
                };
                if is_write {
                    writes.fetch_add(1, Ordering::SeqCst);
                }
                let (status, body) = if request.contains("selfsubjectaccessreviews") {
                    let access = serde_json::json!({
                        "apiVersion": "authorization.k8s.io/v1", "kind": "SelfSubjectAccessReview",
                        "metadata": {}, "spec": {}, "status": { "allowed": true }
                    });
                    ("201 Created", access)
                } else if is_write && overloaded {
                    let busy = serde_json::json!({
                        "apiVersion": "v1", "kind": "Status", "metadata": {}, "status": "Failure",
                        "reason": "ServiceUnavailable", "message": "etcd leader changed", "code": 503
                    });
                    ("503 Service Unavailable", busy)
                } else if !is_accepted {
                    let conflict = serde_json::json!({
                        "apiVersion": "v1", "kind": "Status", "metadata": {}, "status": "Failure",
                        "reason": "Conflict", "message": "the object has been modified", "code": 409
                    });
                    ("409 Conflict", conflict)
                } else {
                    let deployment = serde_json::json!({
                        "apiVersion": "apps/v1", "kind": "Deployment", "spec": { "replicas": 2 },
                        "metadata": { "name": "checkout-api", "namespace": "payments", "resourceVersion": "7", "uid": "live-uid" }
                    });
                    ("200 OK", deployment)
                };
                let body = body.to_string();
                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                finish_http_response(&mut socket, &response).await;
            });
        }
    }

    /// An engine whose active context is the API server at `url`, and a request to scale its
    /// Deployment. The request comes from a list that is older than the live object.
    async fn engine_and_scale_request(url: &str) -> (WackOpsEngine, MutationRequest) {
        let engine = WackOpsEngine::new_for_test();
        let ctx = ContextId::new("prod");
        engine.apply_kubeconfigs(prod_kubeconfig(url)).await;
        engine.set_write_mode(ctx.clone(), true, None).await;

        let req = MutationRequest {
            context_id: ctx.clone(),
            target: ResourceRef {
                context_id: ctx.clone(),
                api_version: "apps/v1".into(),
                kind: "Deployment".into(),
                plural: "deployments".into(),
                namespace: Some("payments".into()),
                name: "checkout-api".into(),
                uid: "live-uid".into(),
                resource_version: Some("3".into()),
            },
            mutation_kind: MutationKind::Scale,
            desired_replicas: Some(4),
            yaml_content: None,
            config_map_data: None,
            target_revision: None,
            preview_id: None,
            ai_attribution: None,
        };
        (engine, req)
    }

    #[tokio::test]
    async fn change_runs_once_against_the_object_its_preview_read() {
        let (url, _) = serve_deployment(false).await;
        let (engine, mut req) = engine_and_scale_request(&url).await;
        let preview = engine.preview_action(req.clone()).await.unwrap();
        assert!(preview.can_execute, "{:?}", preview.blocked_reason);
        req.preview_id = Some(preview.preview_id);

        let mut altered = req.clone();
        altered.desired_replicas = Some(9);
        let rejected = engine.execute_action(altered, None).await;
        assert_eq!(rejected.error.unwrap().code, "PREVIEW_MISMATCH");
        let first = engine.execute_action(req.clone(), None).await;
        assert!(first.succeeded, "{}", first.message);
        let again = engine.execute_action(req.clone(), None).await;
        assert_eq!(again.error.unwrap().code, "PREVIEW_MISMATCH");

        req.mutation_kind = MutationKind::Delete;
        req.preview_id = None;
        let preview = engine.preview_action(req.clone()).await.unwrap();
        req.preview_id = Some(preview.preview_id);
        let deleted = engine
            .execute_action(req, Some("checkout-api".into()))
            .await;
        assert!(deleted.succeeded, "{}", deleted.message);
    }

    #[tokio::test]
    async fn delete_preview_refuses_an_object_recreated_under_the_same_name() {
        let (url, _) = serve_deployment(false).await;
        let (engine, mut req) = engine_and_scale_request(&url).await;
        req.mutation_kind = MutationKind::Delete;
        req.target.uid = "deleted-earlier".into();

        let preview = engine.preview_action(req).await.unwrap();
        assert!(!preview.can_execute);
        assert!(preview.blocked_reason.unwrap().contains("recreated"));
    }

    #[tokio::test]
    async fn write_the_server_may_have_run_is_sent_once_and_reported_as_unknown() {
        let (url, writes) = serve_deployment(true).await;
        let (engine, mut req) = engine_and_scale_request(&url).await;
        let preview = engine.preview_action(req.clone()).await.unwrap();
        req.preview_id = Some(preview.preview_id);

        let context = req.context_id.clone();
        let run = engine.execute_action(req, None);
        let result = tokio::time::timeout(Duration::from_secs(10), run).await;
        assert_eq!(writes.load(Ordering::SeqCst), 1);
        assert_eq!(result.unwrap().error.unwrap().code, "OUTCOME_UNKNOWN");
        let activity = engine.list_activity(Some(context.as_str()), 1);
        assert_eq!(activity[0].outcome, "unknown");
    }

    #[tokio::test]
    async fn no_change_runs_without_a_preview_that_allowed_it() {
        let engine = WackOpsEngine::new_for_test();
        engine.enable_demo_mode().await;
        let ctx = ContextId::new(DEMO_CTX_PRIMARY);
        let (cur_gen, _, _) = engine.select_context(ctx.clone()).await;
        let scope = NamespaceScope::Single {
            namespace: "payments".into(),
        };
        let deployments =
            || engine.list_resources(&ctx, cur_gen, "deployments", Some("apps/v1"), &scope);
        let before = deployments().await.data.unwrap();
        let target = before
            .iter()
            .find(|d| d.resource_ref.name == "checkout-api")
            .unwrap()
            .resource_ref
            .clone();
        let request = |mutation_kind| MutationRequest {
            context_id: ctx.clone(),
            target: target.clone(),
            mutation_kind,
            desired_replicas: Some(4),
            yaml_content: None,
            config_map_data: None,
            target_revision: None,
            preview_id: None,
            ai_attribution: None,
        };
        let run = async |req| {
            let result = engine
                .execute_action(req, Some("checkout-api".into()))
                .await;
            result.error.map(|e| e.code)
        };

        // Previewed in Read-Only mode, so that preview did not allow the change.
        let mut blocked = request(MutationKind::Scale);
        let preview = engine.preview_action(blocked.clone()).await.unwrap();
        assert!(!preview.can_execute);
        blocked.preview_id = Some(preview.preview_id);
        engine.set_write_mode(ctx.clone(), true, None).await;
        assert_eq!(run(blocked).await.as_deref(), Some("PREVIEW_BLOCKED"));

        for kind in [
            MutationKind::Scale,
            MutationKind::Restart,
            MutationKind::Delete,
            MutationKind::ApplyYaml,
            MutationKind::PatchYaml,
            MutationKind::CreateYaml,
            MutationKind::PatchConfigMap,
            MutationKind::RolloutUndo,
            MutationKind::SuspendCronJob,
            MutationKind::ResumeCronJob,
        ] {
            let code = run(request(kind)).await;
            assert_eq!(code.as_deref(), Some("PREVIEW_REQUIRED"), "{kind:?}");
        }

        let after = deployments().await.data.unwrap();
        assert_eq!(after.len(), before.len());
        let replicas = after
            .iter()
            .find(|d| d.resource_ref.name == "checkout-api")
            .unwrap()
            .replicas_desired;
        assert_eq!(replicas, Some(2));
    }

    #[tokio::test]
    async fn read_only_blocks_pod_exec_until_write_mode_enabled() {
        let engine = WackOpsEngine::new_for_test();
        engine.enable_demo_mode().await;
        let ctx_a = ContextId::new(DEMO_CTX_PRIMARY);
        let _ = engine.select_context(ctx_a.clone()).await;

        // Read-Only default MUST reject exec
        let blocked = engine
            .exec_pod_command(
                &ctx_a,
                "payments",
                "checkout-api-6f9c8d-a1b2",
                Some("api".into()),
                vec!["id".into()],
            )
            .await;
        assert!(blocked.is_err());
        let err = blocked.unwrap_err();
        assert_eq!(err.code, "READ_ONLY_GUARD");

        // Enabling Write Mode permits exec and logs activity
        engine.set_write_mode(ctx_a.clone(), true, None).await;
        let ok = engine
            .exec_pod_command(
                &ctx_a,
                "payments",
                "checkout-api-6f9c8d-a1b2",
                Some("api".into()),
                vec!["id".into()],
            )
            .await;
        assert!(ok.is_ok());
        assert!(ok.unwrap().contains("uid=1000"));

        let activity = engine.list_activity(Some(ctx_a.as_str()), 10);
        assert_eq!(activity.len(), 2);
        assert!(activity.iter().any(|a| a.action == "Exec" && a.outcome == "blocked"));
        assert!(activity.iter().any(|a| a.action == "Exec" && a.outcome == "succeeded"));
    }

    /// Serves one pod exec over WebSocket: sends each `(channel, payload)` frame, then closes.
    async fn serve_exec(listener: TcpListener, frames: Vec<(u8, String)>) {
        use futures::SinkExt;
        use tokio_tungstenite::tungstenite::{
            Message,
            handshake::server::{Request, Response},
        };

        let (stream, _) = listener.accept().await.unwrap();
        #[allow(clippy::result_large_err)]
        let accept_v5 = |_: &Request, mut res: Response| {
            res.headers_mut().insert(
                "sec-websocket-protocol",
                "v5.channel.k8s.io".parse().unwrap(),
            );
            Ok(res)
        };
        let mut ws = tokio_tungstenite::accept_hdr_async(stream, accept_v5)
            .await
            .unwrap();
        for (channel, payload) in frames {
            let frame = [&[channel], payload.as_bytes()].concat();
            ws.send(Message::Binary(frame.into())).await.unwrap();
        }
        let _ = ws.close(None).await;
    }

    /// Runs an exec against `serve_exec` and returns its error and the one activity entry.
    async fn run_failing_exec(frames: Vec<(u8, String)>) -> (ErrorDetail, ActivityEntry) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(serve_exec(listener, frames));

        let engine = WackOpsEngine::new_for_test();
        engine.enable_demo_mode().await;
        let ctx = ContextId::new(DEMO_CTX_PRIMARY);
        engine.demo_clusters.write().await.remove(&ctx);
        let client = Client::try_from(kube::Config::new(url.parse().unwrap())).unwrap();
        engine
            .contexts
            .write()
            .await
            .get_mut(&ctx)
            .unwrap()
            .stream_client = Some(client);
        engine.set_write_mode(ctx.clone(), true, None).await;

        let err = engine
            .exec_pod_command(&ctx, "payments", "api-0", None, vec!["report".into()])
            .await
            .unwrap_err();
        let mut activity = engine.list_activity(Some(ctx.as_str()), 10);
        assert_eq!(activity.len(), 1);
        (err, activity.remove(0))
    }

    #[tokio::test]
    async fn failed_exec_output_reaches_the_operator_but_not_session_activity() {
        let status = serde_json::json!({
            "kind": "Status",
            "apiVersion": "v1",
            "metadata": {},
            "status": "Failure",
            "reason": "NonZeroExitCode",
            "message": "command terminated with non-zero exit code: exit status 3"
        });
        let (err, activity) = run_failing_exec(vec![
            (1, "customer row 4471".into()),
            (3, status.to_string()),
        ])
        .await;
        assert_eq!(err.code, "EXEC_NONZERO_EXIT");
        assert!(err.message.contains("customer row 4471"));
        assert_eq!(activity.outcome, "failed");
        assert_eq!(
            activity.error_message.as_deref(),
            Some("command terminated with non-zero exit code: exit status 3")
        );
    }

    /// Allows every access review, never answers an exec or a log follow, and opens port-forwards
    /// that send "hi".
    async fn serve_streams(listener: TcpListener) {
        use futures::{SinkExt, StreamExt};
        use tokio_tungstenite::tungstenite::{
            Message,
            handshake::server::{Request, Response},
        };
        while let Ok((mut socket, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut head = [0u8; 1024];
                let n = socket.peek(&mut head).await.unwrap();
                let head = String::from_utf8_lossy(&head[..n]).to_string();
                if head.contains("/exec?") || head.contains("/log?") {
                    std::future::pending::<()>().await;
                }
                if !head.contains("/portforward") {
                    read_complete_http_request(&mut socket).await;
                    let body = r#"{"apiVersion":"authorization.k8s.io/v1","kind":"SelfSubjectAccessReview","metadata":{},"spec":{},"status":{"allowed":true}}"#;
                    let response = format!(
                        "HTTP/1.1 201 Created\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    finish_http_response(&mut socket, &response).await;
                    return;
                }
                #[allow(clippy::result_large_err)]
                let accept_v4 = |_: &Request, mut res: Response| {
                    res.headers_mut().insert(
                        "sec-websocket-protocol",
                        "v4.channel.k8s.io".parse().unwrap(),
                    );
                    Ok(res)
                };
                let mut ws = tokio_tungstenite::accept_hdr_async(socket, accept_v4)
                    .await
                    .unwrap();
                // Each channel starts with the port number, 8080, in little endian
                for frame in [&b"\x00\x90\x1f"[..], b"\x01\x90\x1f", b"\x00hi"] {
                    ws.send(Message::Binary(frame.to_vec().into()))
                        .await
                        .unwrap();
                }
                while let Some(Ok(_)) = ws.next().await {}
            });
        }
    }

    async fn engine_with_streams() -> (WackOpsEngine, ContextId) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(serve_streams(listener));
        let engine = WackOpsEngine::new_for_test();
        engine.enable_demo_mode().await;
        let ctx = ContextId::new(DEMO_CTX_PRIMARY);
        engine.demo_clusters.write().await.remove(&ctx);
        let client = Client::try_from(kube::Config::new(url.parse().unwrap())).unwrap();
        {
            let mut contexts = engine.contexts.write().await;
            let rt = contexts.get_mut(&ctx).unwrap();
            rt.client = Some(client.clone());
            rt.stream_client = Some(client);
        }
        engine.set_write_mode(ctx.clone(), true, None).await;
        (engine, ctx)
    }

    #[tokio::test]
    async fn exec_the_server_never_answers_times_out() {
        let (engine, ctx) = engine_with_streams().await;
        let exec = engine.exec_pod_command(&ctx, "payments", "api-0", None, vec!["id".into()]);
        let result = tokio::time::timeout(STREAM_OPEN_TIMEOUT * 5, exec).await;
        let err = result.expect("exec hangs").unwrap_err();
        assert_eq!(err.code, "REQUEST_TIMEOUT");
    }

    /// Starts a port-forward and opens one local connection through it to the pod.
    async fn open_port_forward(
        engine: &WackOpsEngine,
        ctx: ContextId,
    ) -> (PortForwardInfo, TcpStream) {
        let info = engine
            .start_port_forward(ctx, "payments".into(), "api-0".into(), 8080, 0)
            .await
            .unwrap();
        let mut local = TcpStream::connect(&info.bind_address).await.unwrap();
        let mut greeting = [0u8; 2];
        local.read_exact(&mut greeting).await.unwrap();
        assert_eq!(&greeting, b"hi");
        (info, local)
    }

    async fn assert_closed(mut local: TcpStream) {
        let mut rest = [0u8; 2];
        let read = tokio::time::timeout(Duration::from_secs(5), local.read(&mut rest)).await;
        assert!(matches!(read, Ok(Ok(0) | Err(_))), "still open: {read:?}");
    }

    #[tokio::test]
    async fn stopping_a_port_forward_closes_its_open_connections() {
        let (engine, ctx) = engine_with_streams().await;
        let (info, local) = open_port_forward(&engine, ctx).await;
        engine.stop_port_forward(&info.id).await;
        assert_closed(local).await;
    }

    #[tokio::test]
    async fn context_removed_from_the_kubeconfig_takes_its_streams_with_it() {
        let (engine, ctx) = engine_with_streams().await;
        let (_, local) = open_port_forward(&engine, ctx.clone()).await;
        // The follow task owns `following`, so the channel closes when the task ends.
        let (following, mut ended) = tokio::sync::mpsc::unbounded_channel::<()>();
        let (pod, ns) = ("silent".to_string(), "payments".to_string());
        let emit = move |_| drop(following.clone());
        let generation = engine.current_generation().await;
        engine
            .start_log_stream(ctx, generation, ns, pod, None, false, false, 10, emit)
            .await
            .unwrap();

        engine
            .apply_kubeconfigs(prod_kubeconfig("http://127.0.0.1:1"))
            .await;
        assert!(engine.list_port_forwards().await.is_empty());
        assert_closed(local).await;
        let followed = tokio::time::timeout(Duration::from_secs(5), ended.recv()).await;
        assert!(followed.is_ok(), "the log follow is still running");
    }

    #[tokio::test]
    async fn exec_without_an_exit_status_is_not_reported_as_success() {
        let (err, activity) = run_failing_exec(vec![(1, "partial output".into())]).await;
        assert_eq!(err.code, "EXEC_STATUS_UNKNOWN");
        assert!(err.message.contains("partial output"));
        assert_eq!(activity.outcome, "failed");
    }

    #[tokio::test]
    async fn home_overview_never_counts_succeeded_pods_as_running() {
        let engine = WackOpsEngine::new_for_test();
        engine.enable_demo_mode().await;
        let ctx_a = ContextId::new(DEMO_CTX_PRIMARY);
        let (cur_gen, _, _) = engine.select_context(ctx_a.clone()).await;

        // Inject a Succeeded Job pod into the demo cluster
        {
            let mut demos = engine.demo_clusters.write().await;
            let demo = demos.get_mut(&ctx_a).unwrap();
            let mut completed_pod = demo
                .resources
                .iter()
                .find(|r| r.resource_ref.kind == "Pod")
                .unwrap()
                .clone();
            completed_pod.resource_ref.name = "nightly-sync-job-0".into();
            completed_pod.resource_ref.uid = "demo-pod-succeeded-1".into();
            completed_pod.status_label = "Succeeded".into();
            completed_pod.health = wackops_domain::HealthStatus::Info;
            demo.resources.push(completed_pod);
        }

        let overview = engine
            .build_home_overview(&ctx_a, cur_gen, &NamespaceScope::AllNamespaces)
            .await;
        assert_eq!(overview.pods_total, Some(11));
        assert_eq!(overview.pods_running, Some(8));
        assert_eq!(overview.pods_succeeded, Some(1));
        assert_eq!(overview.pods_failing, Some(1));
    }

    #[tokio::test]
    async fn apply_yaml_enforces_preview_hash_security_linter_and_ai_attribution() {
        let engine = WackOpsEngine::new_for_test();
        engine.enable_demo_mode().await;
        let ctx_a = ContextId::new(DEMO_CTX_PRIMARY);
        let (cur_gen, _, _) = engine.select_context(ctx_a.clone()).await;
        engine.set_write_mode(ctx_a.clone(), true, None).await;

        let dep = engine
            .list_resources(
                &ctx_a,
                cur_gen,
                "deployments",
                Some("apps/v1"),
                &NamespaceScope::Single {
                    namespace: "payments".into(),
                },
            )
            .await
            .data
            .unwrap()
            .into_iter()
            .find(|d| d.resource_ref.name == "checkout-api")
            .unwrap();

        let risky_yaml = "apiVersion: apps/v1\nkind: Deployment\nmetadata:\n  name: checkout-api\n  namespace: payments\nspec:\n  replicas: 3\n  template:\n    spec:\n      containers:\n        - name: api\n          image: ghcr.io/org/api:v2\n          securityContext:\n            privileged: true\n";
        let req = MutationRequest {
            context_id: ctx_a.clone(),
            target: dep.resource_ref.clone(),
            mutation_kind: MutationKind::ApplyYaml,
            desired_replicas: None,
            yaml_content: Some(risky_yaml.into()),
            config_map_data: None,
            target_revision: None,
            preview_id: None,
            ai_attribution: Some("ollama/qwen2.5".into()),
        };
        let preview = engine.preview_action(req.clone()).await.unwrap();
        assert!(!preview.security_warnings.is_empty());
        assert!(preview.requires_typed_confirmation);

        // Tampered payload with original preview_id MUST be rejected
        let mut tampered = req.clone();
        tampered.preview_id = Some(preview.preview_id.clone());
        tampered.yaml_content = Some(risky_yaml.replace("replicas: 3", "replicas: 9"));
        let drift_res = engine
            .execute_action(tampered, Some("checkout-api".into()))
            .await;
        assert!(!drift_res.succeeded);
        assert_eq!(drift_res.error.unwrap().code, "PREVIEW_MISMATCH");

        // Fresh preview + missing typed confirmation MUST be rejected
        let preview2 = engine.preview_action(req.clone()).await.unwrap();
        let mut exec_req = req.clone();
        exec_req.preview_id = Some(preview2.preview_id);
        let no_confirm = engine.execute_action(exec_req.clone(), None).await;
        assert!(!no_confirm.succeeded);
        assert_eq!(no_confirm.error.unwrap().code, "CONFIRMATION_REQUIRED");

        // Fresh preview + exact typed confirmation succeeds and logs AI attribution
        let preview3 = engine.preview_action(req.clone()).await.unwrap();
        let mut ok_req = req;
        ok_req.preview_id = Some(preview3.preview_id);
        let ok = engine
            .execute_action(ok_req, Some("checkout-api".into()))
            .await;
        assert!(ok.succeeded);
        let act = engine.list_activity(Some(ctx_a.as_str()), 5);
        assert!(
            act[0]
                .summary
                .contains("[AI-drafted, human-approved; ollama/qwen2.5]")
        );
    }

    #[tokio::test]
    async fn a_yaml_draft_runs_as_the_change_that_the_preview_showed() {
        let engine = WackOpsEngine::new_for_test();
        engine.enable_demo_mode().await;
        let ctx = ContextId::new(DEMO_CTX_PRIMARY);
        engine.select_context(ctx.clone()).await;
        engine.set_write_mode(ctx.clone(), true, None).await;
        let draft = |name: &str| MutationRequest {
            context_id: ctx.clone(),
            target: ResourceRef {
                context_id: ctx.clone(),
                api_version: "apps/v1".into(),
                kind: "Deployment".into(),
                plural: "deployments".into(),
                namespace: Some("payments".into()),
                name: name.into(),
                uid: String::new(),
                resource_version: None,
            },
            mutation_kind: MutationKind::PatchYaml,
            desired_replicas: None,
            yaml_content: Some(format!(
                "apiVersion: apps/v1\nkind: Deployment\nmetadata:\n  name: {name}\nspec:\n  paused: true\n"
            )),
            config_map_data: None,
            target_revision: None,
            preview_id: None,
            ai_attribution: Some("ollama/model".into()),
        };
        for (name, kind, action) in [
            ("checkout-api", MutationKind::PatchYaml, "Change Deployment"),
            ("brand-new", MutationKind::CreateYaml, "Create Deployment"),
        ] {
            let mut req = draft(name);
            let preview = engine.preview_action(req.clone()).await.unwrap();
            assert_eq!(preview.mutation_kind, kind);
            let mut lines = preview.diff_lines.iter();
            assert!(lines.all(|l| l.kind == DiffLineKind::Added), "{name}");
            req.preview_id = Some(preview.preview_id);
            let result = engine.execute_action(req, None).await;
            assert!(result.succeeded, "{}", result.message);
            assert!(result.message.starts_with(action), "{}", result.message);
        }
    }

    #[tokio::test]
    async fn an_ai_answer_outlives_a_change_of_the_namespace_but_not_of_the_cluster() {
        use tokio::io::AsyncWriteExt;
        use wackops_domain::{AiStreamPayload, PrepareAiPromptRequest};

        let engine = WackOpsEngine::new_for_test();
        engine.enable_demo_mode().await;
        let cluster = ContextId::new(DEMO_CTX_PRIMARY);
        let (chosen, _, _) = engine.select_context(cluster.clone()).await;
        // Answers only when the test says so
        let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}/v1", server.local_addr().unwrap());
        let profile = serde_json::json!({
            "id": null, "name": "Local", "preset": "custom", "baseUrl": address, "model": "m",
            "authMode": { "mode": "none" }, "proxyMode": { "mode": "direct" },
            "structuredOutputMode": "promptOnly", "caCertPath": null,
            "allowInsecureLanHttp": false, "firstByteTimeoutSecs": 30,
            "maxOutputTokens": 1024, "temperature": 0.1, "isDefault": true
        });
        engine
            .save_ai_profile(serde_json::from_value(profile).unwrap())
            .await
            .unwrap();
        let mut settings = engine.get_ai_settings();
        settings.enabled = true;
        engine.save_ai_settings(settings).unwrap();
        let question = |generation| {
            let request = serde_json::json!({
                "contextId": cluster.clone(), "generation": generation,
                "taskKind": "askQuestion", "userPrompt": "Is it healthy?"
            });
            serde_json::from_value::<PrepareAiPromptRequest>(request).unwrap()
        };
        let in_payments = NamespaceScope::Single {
            namespace: "payments".into(),
        };
        let (events, mut received) = tokio::sync::mpsc::unbounded_channel();
        let ask = async |manifest_id: &str| {
            let events = events.clone();
            let sent = engine.send_ai_prompt(manifest_id, move |event| {
                let _ = events.send(event.payload);
            });
            sent.await.unwrap();
            let (mut connection, _) = server.accept().await.unwrap();
            let _ = connection.read(&mut [0; 1024]).await.unwrap();
            connection
        };
        let mut end = async || loop {
            match received.recv().await.unwrap() {
                AiStreamPayload::Started { .. } | AiStreamPayload::Delta { .. } => {}
                payload => return payload,
            }
        };

        // Prepared and sent on both sides of a change of the namespace
        let prepared = engine.prepare_ai_prompt(question(chosen)).await.unwrap();
        engine.set_namespace_scope(in_payments).await;
        let mut connection = ask(&prepared.manifest_id).await;
        let later = engine
            .set_namespace_scope(NamespaceScope::AllNamespaces)
            .await;
        let body = "data: {\"choices\":[{\"delta\":{\"content\":\"Yes.\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
        let reply = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        );
        connection.write_all(reply.as_bytes()).await.unwrap();
        let AiStreamPayload::Completed { result, .. } = end().await else {
            panic!("the answer did not arrive");
        };
        assert_eq!(result.raw_markdown, "Yes.");

        // Leaving the cluster stops the answer, and coming back does not revive a request
        let waiting = engine.prepare_ai_prompt(question(later)).await.unwrap();
        let _connection = ask(&waiting.manifest_id).await;
        let staged = engine.prepare_ai_prompt(question(later)).await.unwrap();
        // As if it was still being prepared during the change
        let late = engine.prepare_ai_prompt(question(later)).await.unwrap();
        let record = engine
            .staged_manifests
            .write()
            .await
            .remove(&late.manifest_id)
            .unwrap();
        let (elsewhere, _, _) = engine
            .select_context(ContextId::new(DEMO_CTX_RESTRICTED))
            .await;
        assert!(matches!(end().await, AiStreamPayload::Cancelled { .. }));
        let left = engine.prepare_ai_prompt(question(elsewhere)).await;
        assert_eq!(left.unwrap_err().code, "STALE_CONTEXT_GENERATION");
        engine.select_context(cluster.clone()).await;
        let send = engine.send_ai_prompt(&staged.manifest_id, |_| {}).await;
        assert_eq!(send.unwrap_err().code, "MANIFEST_EXPIRED");
        engine
            .staged_manifests
            .write()
            .await
            .insert(late.manifest_id.clone(), record);
        let send = engine.send_ai_prompt(&late.manifest_id, |_| {}).await;
        assert_eq!(send.unwrap_err().code, "STALE_CONTEXT_GENERATION");
        let old = engine.prepare_ai_prompt(question(later)).await;
        assert_eq!(old.unwrap_err().code, "STALE_CONTEXT_GENERATION");
    }

    #[tokio::test]
    async fn ai_orchestrator_enforces_opt_in_secret_block_context_policy_and_generation_purge() {
        use wackops_domain::{
            AiAttachmentSpec, AiAuthMode, AiContextEgressPolicy, AiProviderPreset,
            AiProviderProfileInput, AiProxyMode, AiStructuredOutputMode, AiTaskKind,
            PrepareAiPromptRequest,
        };

        let engine = WackOpsEngine::new_for_test();
        engine.enable_demo_mode().await;
        let ctx_a = ContextId::new(DEMO_CTX_PRIMARY);
        let ctx_b = ContextId::new(DEMO_CTX_RESTRICTED);
        let (gen1, _, _) = engine.select_context(ctx_a.clone()).await;

        // 1. Disabled by default -> prepare_ai_prompt MUST fail
        assert!(!engine.get_ai_settings().enabled);
        let err_disabled = engine
            .prepare_ai_prompt(PrepareAiPromptRequest {
                context_id: ctx_a.clone(),
                generation: gen1,
                task_kind: AiTaskKind::DiagnoseIncident,
                profile_id: None,
                user_prompt: "Explain crash".into(),
                attachments: Vec::new(),
                disabled_attachment_ids: Vec::new(),
                scrub_network_and_pii: None,
                max_context_tokens: None,
            })
            .await
            .unwrap_err();
        assert_eq!(err_disabled.code, "AI_DISABLED");

        // 2. Configure local profile + enable AI
        let prof = engine
            .save_ai_profile(AiProviderProfileInput {
                id: None,
                name: "Local Ollama".into(),
                preset: AiProviderPreset::Ollama,
                base_url: "http://127.0.0.1:11434".into(),
                model: "qwen2.5:14b".into(),
                auth_mode: AiAuthMode::None,
                proxy_mode: AiProxyMode::Direct,
                structured_output_mode: AiStructuredOutputMode::Auto,
                ca_cert_path: None,
                allow_insecure_lan_http: false,
                first_byte_timeout_secs: 30,
                max_output_tokens: 1024,
                temperature: 0.15,
                is_default: true,
            })
            .await
            .unwrap();
        let mut settings = engine.get_ai_settings();
        settings.enabled = true;
        engine.save_ai_settings(settings).unwrap();

        // 3. Secret YAML attachment MUST NEVER leak secret values
        let secret_ref = ResourceRef {
            context_id: ctx_a.clone(),
            api_version: "v1".into(),
            kind: "Secret".into(),
            plural: "secrets".into(),
            namespace: Some("payments".into()),
            name: "checkout-signing".into(),
            uid: "demo-secret-1".into(),
            resource_version: Some("1001".into()),
        };
        let manifest = engine
            .prepare_ai_prompt(PrepareAiPromptRequest {
                context_id: ctx_a.clone(),
                generation: gen1,
                task_kind: AiTaskKind::ExplainResource,
                profile_id: Some(prof.id.clone()),
                user_prompt: "Explain this resource".into(),
                attachments: vec![AiAttachmentSpec::ResourceYaml { target: secret_ref }],
                disabled_attachment_ids: Vec::new(),
                scrub_network_and_pii: None,
                max_context_tokens: None,
            })
            .await
            .unwrap();
        assert_eq!(manifest.attachments.len(), 1);
        assert!(manifest.attachments[0]
            .redacted_preview
            .contains("hard-blocked from AI egress"));
        assert!(!manifest.attachments[0].redacted_preview.contains("whsec_"));

        // The AI is told that usage was not read, not why it might be missing
        let pods = engine
            .list_resources(
                &ctx_a,
                gen1,
                "pods",
                Some("v1"),
                &NamespaceScope::AllNamespaces,
            )
            .await;
        let pods = pods.data.unwrap();
        let all_pods: Vec<_> = pods.iter().map(|p| p.resource_ref.clone()).collect();
        let pod = pods
            .into_iter()
            .find(|p| p.status_label == "CrashLoopBackOff")
            .unwrap()
            .resource_ref;
        let mut quiet = None;
        for other in all_pods {
            let detail = engine.get_detail(&other, gen1).await.data.unwrap();
            if detail.events.is_empty() && detail.events_error.is_none() {
                quiet = Some(other);
                break;
            }
        }
        let log_line = |seq, text: &str| wackops_domain::LogLine {
            seq,
            timestamp: None,
            text: text.into(),
        };
        let logs = AiAttachmentSpec::PodLogs {
            namespace: "payments".into(),
            pod_name: pod.name.clone(),
            container: None,
            previous: true,
            lines: vec![log_line(1, "starting"), log_line(2, "ready")],
        };
        let summary = engine
            .prepare_ai_prompt(PrepareAiPromptRequest {
                context_id: ctx_a.clone(),
                generation: gen1,
                task_kind: AiTaskKind::ExplainResource,
                profile_id: Some(prof.id.clone()),
                user_prompt: "Explain this resource".into(),
                attachments: vec![
                    AiAttachmentSpec::ResourceSummary { target: pod },
                    logs,
                    AiAttachmentSpec::ResourceEvents {
                        target: quiet.unwrap(),
                        max_events: None,
                    },
                ],
                disabled_attachment_ids: Vec::new(),
                scrub_network_and_pii: None,
                max_context_tokens: None,
            })
            .await
            .unwrap();
        assert!(
            summary.attachments[0]
                .redacted_preview
                .contains("Live CPU and memory usage was not read")
        );
        // The limit of one question, which leaves the settings as they are
        let within = async |limit: Option<u32>, without: &[String]| {
            let request = PrepareAiPromptRequest {
                context_id: ctx_a.clone(),
                generation: gen1,
                task_kind: AiTaskKind::ExplainResource,
                profile_id: Some(prof.id.clone()),
                user_prompt: "Explain this resource".into(),
                attachments: vec![AiAttachmentSpec::PodLogs {
                    namespace: "payments".into(),
                    pod_name: "checkout-0".into(),
                    container: None,
                    previous: false,
                    lines: (1..=200)
                        .map(|seq| log_line(seq, &format!("GET /orders/{seq} 200")))
                        .collect(),
                }],
                disabled_attachment_ids: without.to_vec(),
                scrub_network_and_pii: None,
                max_context_tokens: limit,
            };
            engine.prepare_ai_prompt(request).await.unwrap()
        };
        let tight = within(Some(2048), &[]).await;
        assert!(tight.attachments[0].truncated);
        let roomier = tight.roomier_limit.unwrap();
        let whole = within(Some(roomier), &[]).await;
        assert!(!whole.attachments[0].truncated);
        assert_eq!(
            (whole.max_context_tokens, whole.roomier_limit),
            (roomier, None)
        );
        assert_eq!(within(None, &[]).await.max_context_tokens, 8192);
        // What the user switched off is not missing
        let without = within(Some(2048), &[tight.attachments[0].id.clone()]).await;
        let off = &without.attachments[0];
        assert!(!off.included && !off.left_out && without.roomier_limit.is_none());
        let just_enough = without.estimated_tokens + 20;
        let without = within(Some(just_enough), &[tight.attachments[0].id.clone()]).await;
        assert_eq!(without.roomier_limit, None);

        // It also learns how a container's previous run ended, and that logs are only a part
        assert!(
            summary.attachments[0]
                .redacted_preview
                .contains("previous run ended: reason=Error, exitCode=1")
        );
        assert!(summary.attachments.iter().any(|a| {
            a.redacted_preview
                .contains("the last 2 of the 2 lines loaded in the app")
        }));

        // What is known covers only a part of the past
        let sent = |kind: &str| {
            let found = summary.attachments.iter().find(|a| a.kind == kind);
            &found.unwrap().redacted_preview
        };
        assert!(sent("summary").contains("how the runs before that one ended is not known"));
        assert!(sent("events").contains("so this says nothing about earlier"));

        // A check-up sends the counts and the findings that the interface has just read
        let scope = NamespaceScope::AllNamespaces;
        let overview = engine.build_home_overview(&ctx_a, gen1, &scope).await;
        let report = engine
            .get_incidents(&ctx_a, gen1, &scope)
            .await
            .data
            .unwrap();
        let attachments = serde_json::from_value(serde_json::json!([
            { "kind": "clusterOverview", "scope": &scope, "overview": overview },
            { "kind": "incidents", "findings": report.findings }
        ]));
        let check = engine
            .prepare_ai_prompt(PrepareAiPromptRequest {
                context_id: ctx_a.clone(),
                generation: gen1,
                task_kind: serde_json::from_value(serde_json::json!("checkCluster")).unwrap(),
                profile_id: Some(prof.id.clone()),
                user_prompt: "What is wrong?".into(),
                attachments: attachments.unwrap(),
                disabled_attachment_ids: Vec::new(),
                scrub_network_and_pii: None,
                max_context_tokens: None,
            })
            .await
            .unwrap();
        let text = |i: usize| check.attachments[i].redacted_preview.as_str();
        assert!(text(0).starts_with("Scope: All namespaces\nKubernetes: v"));
        assert!(text(0).contains("\nNodes: ") && !text(0).contains("could not be read"));
        for attachment in &check.attachments {
            assert!(!attachment.redacted_preview.contains("[REDACTED"));
        }
        assert!(
            text(1).starts_with("Found: ") && text(1).contains("\nActive now:\n- [Critical] [")
        );

        // A question about a GPU node has what the details panel shows
        let node = ResourceRef {
            context_id: ctx_a.clone(),
            api_version: "v1".into(),
            kind: "Node".into(),
            plural: "nodes".into(),
            namespace: None,
            name: "k8s-gpu-01".into(),
            uid: String::new(),
            resource_version: None,
        };
        let details = engine.get_gpu_details(&node, gen1).await.data.unwrap();
        let live = engine.get_gpu_live(&ctx_a, gen1, Some(&node.name)).await;
        let gpu = serde_json::from_value(serde_json::json!({
            "kind": "gpu", "pod": null, "nodes": [details.node], "live": live.data,
            "cluster": { "totals": { "allocatable": 4, "requested": 3, "largestFree": 1, "freeShares": 0 }, "waiting": 3 }
        }));
        let about_gpu = engine
            .prepare_ai_prompt(PrepareAiPromptRequest {
                context_id: ctx_a.clone(),
                generation: gen1,
                task_kind: AiTaskKind::AskQuestion,
                profile_id: Some(prof.id.clone()),
                user_prompt: "Is the GPU used well?".into(),
                attachments: vec![gpu.unwrap()],
                disabled_attachment_ids: Vec::new(),
                scrub_network_and_pii: None,
                max_context_tokens: None,
            })
            .await
            .unwrap();
        let sent = &about_gpu.attachments[0].redacted_preview;
        assert!(sent.contains("\nNode k8s-gpu-01: Ready, "), "{sent}");
        assert!(sent.contains("ask for GPUs: 3, with this one"), "{sent}");
        assert!(
            sent.contains("live GPU data is turned off") && sent.contains("Held by [Pod/"),
            "{sent}"
        );
        // So that an answer can cite them
        let prompts = engine.staged_manifests.read().await;
        let known = &prompts[&about_gpu.manifest_id].bundle.citation_index;
        let holder = (
            "pod".to_string(),
            "chat-70b-predictor-5d9f7c-x2kqp".to_string(),
        );
        assert!(known.resource_keys_lower.contains(&holder));
        drop(prompts);

        // A follow-up carries the conversation as the interface sends it, without secrets
        let conversation = serde_json::from_value(serde_json::json!({
            "kind": "conversation",
            "turns": [{
                "question": "Why?",
                "answer": "[IP_2] uses password=hunter2secret",
                "hiddenNames": [
                    { "placeholder": "[IP_1]", "value": "10.9.9.7" },
                    { "placeholder": "[IP_2]", "value": "10.9.9.9" }
                ]
            }]
        }));
        let follow_up = engine
            .prepare_ai_prompt(PrepareAiPromptRequest {
                context_id: ctx_a.clone(),
                generation: gen1,
                task_kind: AiTaskKind::AskQuestion,
                profile_id: Some(prof.id.clone()),
                user_prompt: "Is [IP_2] or 10.9.9.9 up now, or 10.9.9.8 [Log L4]?".into(),
                attachments: vec![conversation.unwrap()],
                disabled_attachment_ids: Vec::new(),
                scrub_network_and_pii: None,
                max_context_tokens: None,
            })
            .await
            .unwrap();
        assert_eq!(
            follow_up.user_prompt_redacted,
            "Is [IP_2] or [IP_2] up now, or [IP_3] [a log line of answer 1]?"
        );
        let sent = &follow_up.attachments[0];
        assert!(sent.included && sent.kind == "conversation");
        assert!(sent.redacted_preview.starts_with("Question 1: Why?"));
        assert!(sent.redacted_preview.contains("[IP_2] uses"));
        assert!(!sent.redacted_preview.contains("hunter2secret"));

        // 4. Context switch purges staged manifests immediately
        let _ = engine.select_context(ctx_b.clone()).await;
        let send_after_switch = engine
            .send_ai_prompt(&manifest.manifest_id, |_| {})
            .await
            .unwrap_err();
        assert_eq!(send_after_switch.code, "MANIFEST_EXPIRED");

        // 5. Block policy rejects prepare_ai_prompt
        let (gen3, _, _) = engine.select_context(ctx_a.clone()).await;
        engine
            .set_ai_context_policy(ctx_a.clone(), AiContextEgressPolicy::Block, None)
            .unwrap();
        let blocked = engine
            .prepare_ai_prompt(PrepareAiPromptRequest {
                context_id: ctx_a.clone(),
                generation: gen3,
                task_kind: AiTaskKind::DiagnoseIncident,
                profile_id: Some(prof.id),
                user_prompt: "Explain".into(),
                attachments: Vec::new(),
                disabled_attachment_ids: Vec::new(),
                scrub_network_and_pii: None,
                max_context_tokens: None,
            })
            .await
            .unwrap_err();
        assert_eq!(blocked.code, "AI_CONTEXT_BLOCKED");
    }

    pub(crate) fn ai_profile(url: &str) -> wackops_domain::AiProviderProfileInput {
        serde_json::from_value(serde_json::json!({
            "id": "p", "name": "Local", "preset": "ollama", "baseUrl": url, "model": "m",
            "authMode": { "mode": "bearer" }, "proxyMode": { "mode": "direct" }, "isDefault": true
        }))
        .unwrap()
    }

    async fn prepare_prompt(
        engine: &WackOpsEngine,
        ctx: &ContextId,
        generation: Generation,
    ) -> wackops_domain::PreparedPromptManifest {
        let mut settings = engine.get_ai_settings();
        settings.enabled = true;
        engine.save_ai_settings(settings).unwrap();
        engine
            .prepare_ai_prompt(wackops_domain::PrepareAiPromptRequest {
                context_id: ctx.clone(),
                generation,
                task_kind: wackops_domain::AiTaskKind::DiagnoseIncident,
                profile_id: None,
                user_prompt: "Is it healthy? It runs at 10.0.0.7.".into(),
                attachments: Vec::new(),
                disabled_attachment_ids: Vec::new(),
                scrub_network_and_pii: None,
                max_context_tokens: None,
            })
            .await
            .unwrap()
    }

    /// An API server with one crashing Pod that refuses to read the `denied` resources.
    /// It drops the connection for the `lost` ones.
    async fn serve_pod_and_deny(
        listener: TcpListener,
        denied: &'static [&'static str],
        lost: Arc<std::sync::Mutex<Vec<&'static str>>>,
    ) {
        while let Ok((mut socket, _)) = listener.accept().await {
            let lost = Arc::clone(&lost);
            tokio::spawn(async move {
                let Some(request) = read_complete_http_request(&mut socket).await else {
                    return;
                };
                let path = request.split(' ').nth(1).unwrap_or("");
                let resource = path.split('?').next().unwrap_or("");
                if lost.lock().unwrap().iter().any(|l| resource.ends_with(l)) {
                    return;
                }
                let pod = serde_json::json!({
                    "apiVersion": "v1", "kind": "Pod",
                    "metadata": { "name": "api-0", "namespace": "default", "uid": "u-pod" },
                    "status": { "phase": "Running", "containerStatuses": [{
                        "name": "api", "image": "api:1", "ready": false, "restartCount": 3,
                        "state": { "waiting": { "reason": "CrashLoopBackOff" } }
                    }] }
                });
                let (status, body) = if denied.iter().any(|d| resource.ends_with(d)) {
                    let refusal = serde_json::json!({
                        "apiVersion": "v1", "kind": "Status", "metadata": {}, "status": "Failure",
                        "reason": "Forbidden", "message": "access is forbidden", "code": 403
                    });
                    ("403 Forbidden", refusal)
                } else if resource.ends_with("/pods/api-0") {
                    ("200 OK", pod)
                } else if resource.ends_with("/pods") {
                    let pods = serde_json::json!({
                        "apiVersion": "v1", "kind": "PodList", "metadata": {}, "items": [pod]
                    });
                    ("200 OK", pods)
                } else if resource.ends_with("/events") {
                    let events = serde_json::json!({
                        "apiVersion": "v1", "kind": "EventList", "metadata": {}, "items": [{
                            "metadata": {}, "type": "Warning", "reason": "BackOff",
                            "message": "Back-off restarting failed container",
                            "lastTimestamp": (Utc::now() - chrono::Duration::minutes(2)).to_rfc3339(),
                            "involvedObject": { "apiVersion": "v1", "kind": "Pod", "namespace": "default", "name": "deleted-0" }
                        }]
                    });
                    ("200 OK", events)
                } else {
                    let empty = serde_json::json!({
                        "apiVersion": "v1", "kind": "List", "metadata": {}, "items": []
                    });
                    ("200 OK", empty)
                };
                let body = body.to_string();
                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                finish_http_response(&mut socket, &response).await;
            });
        }
    }

    #[tokio::test]
    async fn events_that_could_not_be_read_are_never_reported_as_none() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(serve_pod_and_deny(listener, &["/events"], Arc::default()));
        let engine = WackOpsEngine::new_for_test();
        let ctx = ContextId::new("prod");
        engine.apply_kubeconfigs(prod_kubeconfig(&url)).await;
        let (generation, _, _) = engine.select_context(ctx.clone()).await;
        let pod = ResourceRef {
            context_id: ctx.clone(),
            api_version: "v1".into(),
            kind: "Pod".into(),
            plural: "pods".into(),
            namespace: Some("default".into()),
            name: "api-0".into(),
            uid: "u-pod".into(),
            resource_version: None,
        };

        engine
            .save_ai_profile(ai_profile("http://127.0.0.1:11434/v1"))
            .await
            .unwrap();
        let mut settings = engine.get_ai_settings();
        settings.enabled = true;
        engine.save_ai_settings(settings).unwrap();
        let prompt = engine
            .prepare_ai_prompt(wackops_domain::PrepareAiPromptRequest {
                context_id: ctx.clone(),
                generation,
                task_kind: wackops_domain::AiTaskKind::DiagnoseIncident,
                profile_id: None,
                user_prompt: "Is it healthy?".into(),
                attachments: vec![wackops_domain::AiAttachmentSpec::ResourceEvents {
                    target: pod.clone(),
                    max_events: None,
                }],
                disabled_attachment_ids: Vec::new(),
                scrub_network_and_pii: None,
                max_context_tokens: None,
            })
            .await
            .unwrap();
        let sent = &prompt.attachments[0];
        assert!(!sent.redacted_preview.contains("No recent"), "{sent:?}");
        assert!(
            sent.redacted_preview.contains("could not be read"),
            "{sent:?}"
        );
        assert!(sent.label.contains("not read"), "{sent:?}");

        let detail = engine.get_detail(&pod, generation).await.data.unwrap();
        assert_eq!(detail.events_error.unwrap().http_status, Some(403));
        let home = engine
            .build_home_overview(&ctx, generation, &NamespaceScope::AllNamespaces)
            .await;
        assert_eq!(home.pods_state, RequestState::Live);
        assert_eq!(home.events_state, RequestState::Unauthorized);
    }

    #[test]
    fn old_data_does_not_say_which_gpus_are_free() {
        let context_id = ContextId::new("prod");
        let read = |state, kind: &str, object: serde_json::Value| {
            let object = serde_json::from_value(object).unwrap();
            let plural = format!("{}s", kind.to_lowercase());
            let item = wackops_kube::projection::project_dynamic_object(
                &context_id,
                "v1",
                kind,
                &plural,
                &object,
            );
            let mut list = ScopedResponse::live(
                context_id.clone(),
                Generation(1),
                NamespaceScope::AllNamespaces,
                vec![item],
                1,
            );
            list.state = state;
            list
        };
        let node = serde_json::json!({
            "metadata": { "name": "gpu-1", "uid": "n" },
            "status": {
                "capacity": { "nvidia.com/gpu": "1" }, "allocatable": { "nvidia.com/gpu": "1" },
                "conditions": [{ "type": "Ready", "status": "True" }]
            }
        });
        let pod = serde_json::json!({
            "metadata": { "name": "chat", "namespace": "ai", "uid": "p" },
            "spec": { "containers": [{ "name": "main", "resources": { "limits": { "nvidia.com/gpu": "1" } } }] },
            "status": { "phase": "Pending", "conditions": [{
                "type": "PodScheduled", "status": "False", "reason": "Unschedulable", "message": "no"
            }] }
        });
        let summary = |pods, nodes| {
            let (nothing, events) = (
                || ScopedResponse {
                    data: Some(Vec::new()),
                    ..read(RequestState::Live, "Pod", pod.clone())
                },
                ScopedResponse::live(
                    context_id.clone(),
                    Generation(1),
                    NamespaceScope::AllNamespaces,
                    Vec::new(),
                    1,
                ),
            );
            let (found, _) = find_incidents(
                &mut read(pods, "Pod", pod.clone()),
                read(nodes, "Node", node.clone()),
                nothing(),
                nothing(),
                &events,
                GpuFindings::default(),
            );
            let found = found.unwrap().into_iter();
            let mut blocked = found.filter(|f| f.title.starts_with("No node for GPU Pod"));
            blocked.next().unwrap().summary
        };
        use RequestState::{Live, Stale};
        assert!(summary(Live, Live).contains("something else keeps it"));
        for (pods, nodes) in [(Stale, Stale), (Stale, Live), (Live, Stale)] {
            let summary = summary(pods, nodes);
            assert!(summary.contains("from an earlier read"), "{summary}");
        }
    }

    /// As after a sync that found only the kinds of Kubernetes itself.
    async fn know_kinds(engine: &WackOpsEngine, context_id: &ContextId) {
        let mut contexts = engine.contexts.write().await;
        contexts.get_mut(context_id).unwrap().descriptors_discovered = true;
    }

    #[tokio::test]
    async fn incident_lens_shows_what_it_can_read_and_names_the_rest() {
        let analyze = async |denied: &'static [&'static str]| {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            tokio::spawn(serve_pod_and_deny(listener, denied, Arc::default()));
            let engine = WackOpsEngine::new_for_test();
            let ctx = ContextId::new("prod");
            engine.apply_kubeconfigs(prod_kubeconfig(&url)).await;
            let (generation, _, _) = engine.select_context(ctx.clone()).await;
            know_kinds(&engine, &ctx).await;
            let scope = NamespaceScope::AllNamespaces;
            let lens = engine.get_incidents(&ctx, generation, &scope).await;
            (
                lens,
                engine.build_home_overview(&ctx, generation, &scope).await,
            )
        };

        let (lens, home) = analyze(&["/nodes", "/jobs"]).await;
        assert_eq!(lens.state, RequestState::Live);
        let report = lens.data.unwrap();
        assert!(report.findings.iter().any(|f| f.target.name == "api-0"));
        let unread: Vec<&str> = report.unread.iter().map(|u| u.resource.as_str()).collect();
        assert_eq!(unread, ["Nodes", "Jobs"]);
        assert_eq!(report.unread[0].error.http_status, Some(403));
        assert_eq!(home.incidents_unread, ["Nodes", "Jobs"]);

        let (lens, home) = analyze(&[]).await;
        let report = lens.data.unwrap();
        assert!(report.unread.is_empty());
        let past: Vec<&str> = report
            .findings
            .iter()
            .filter(|f| f.category == FindingCategory::Past)
            .map(|f| f.target.name.as_str())
            .collect();
        assert_eq!(past, ["deleted-0"]);
        assert_eq!(home.incident_count, Some(1));
        assert!(home.incidents_unread.is_empty());

        let (_, home) = analyze(&["/nodes", "/deployments"]).await;
        assert_eq!(home.pods_state, RequestState::Live);
        assert_eq!(home.incident_count, Some(1));
        assert_eq!(home.incidents_unread, ["Nodes", "Deployments"]);

        // Without any Pods there is nothing useful to show
        let (lens, home) = analyze(&["/pods"]).await;
        assert_eq!(home.incident_count, None);
        assert_eq!(lens.state, RequestState::Unauthorized);
        assert!(lens.data.is_none());
    }

    #[tokio::test]
    async fn stale_jobs_count_as_unread_for_incidents() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let lost = Arc::new(std::sync::Mutex::new(Vec::new()));
        tokio::spawn(serve_pod_and_deny(listener, &[], Arc::clone(&lost)));
        let engine = WackOpsEngine::new_for_test();
        let ctx = ContextId::new("prod");
        engine.apply_kubeconfigs(prod_kubeconfig(&url)).await;
        let (generation, _, _) = engine.select_context(ctx.clone()).await;
        know_kinds(&engine, &ctx).await;
        let scope = NamespaceScope::AllNamespaces;
        let home = engine.build_home_overview(&ctx, generation, &scope).await;
        assert!(home.incidents_unread.is_empty());
        assert!(home.workloads_unread.is_empty());

        lost.lock().unwrap().push("/jobs");
        let jobs = engine
            .list_resources(&ctx, generation, "jobs", Some("batch/v1"), &scope)
            .await;
        assert_eq!(jobs.state, RequestState::Stale);
        let home = engine.build_home_overview(&ctx, generation, &scope).await;
        assert_eq!(home.incidents_unread, ["Jobs"]);
        let lens = engine.get_incidents(&ctx, generation, &scope).await;
        assert_eq!(lens.data.unwrap().unread[0].resource, "Jobs");
        assert!(home.workloads_unread.is_empty());

        // Old workloads are still counted, but their health is not known
        let workloads = ["/deployments", "/statefulsets", "/daemonsets", "/cronjobs"];
        lost.lock().unwrap().extend(workloads);
        let home = engine.build_home_overview(&ctx, generation, &scope).await;
        assert_eq!(home.workloads_state, RequestState::Stale);
        assert!(home.statefulsets_total.is_some());
        let unread = ["Deployments", "StatefulSets", "DaemonSets", "CronJobs"];
        assert_eq!(home.workloads_unread, unread);
        lost.lock().unwrap().retain(|path| *path == "/jobs");

        // Cached Pods are still shown, but never as current
        lost.lock().unwrap().push("/pods");
        let lens = engine.get_incidents(&ctx, generation, &scope).await;
        assert_eq!(lens.state, RequestState::Stale);
        let report = lens.data.unwrap();
        assert!(report.findings.iter().any(|f| f.target.name == "api-0"));
        assert_eq!(report.unread[0].resource, "Pods");
        let home = engine.build_home_overview(&ctx, generation, &scope).await;
        assert_eq!(home.connection_state, RequestState::Stale);
        // The warning about a deleted Pod counts again, because its absence is no longer certain
        assert_eq!(home.incident_count, Some(2));
        assert_eq!(home.incidents_unread, ["Pods", "Jobs"]);
    }

    #[tokio::test]
    async fn home_shows_incidents_when_other_reads_get_no_answer() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let lost = Arc::new(std::sync::Mutex::new(vec!["/nodes", "/deployments"]));
        tokio::spawn(serve_pod_and_deny(listener, &[], Arc::clone(&lost)));
        let engine = WackOpsEngine::new_for_test();
        let ctx = ContextId::new("prod");
        engine.apply_kubeconfigs(prod_kubeconfig(&url)).await;
        let (generation, _, _) = engine.select_context(ctx.clone()).await;
        know_kinds(&engine, &ctx).await;
        let scope = NamespaceScope::AllNamespaces;
        let home = engine.build_home_overview(&ctx, generation, &scope).await;
        assert_eq!(home.nodes_state, RequestState::Offline);
        assert_eq!(home.connection_state, RequestState::Live);
        assert_eq!(home.incident_count, Some(1));
        assert_eq!(home.incidents_unread, ["Nodes", "Deployments"]);

        lost.lock().unwrap().push("/pods");
        let engine = WackOpsEngine::new_for_test();
        engine.apply_kubeconfigs(prod_kubeconfig(&url)).await;
        let (generation, _, _) = engine.select_context(ctx.clone()).await;
        let home = engine.build_home_overview(&ctx, generation, &scope).await;
        assert_eq!(home.connection_state, RequestState::Offline);
        assert_eq!(home.incident_count, None);
    }

    #[tokio::test]
    async fn saved_ai_key_never_follows_a_profile_to_another_server() {
        let engine = WackOpsEngine::new_for_test();
        let stored = async || {
            let secrets = Arc::clone(&engine.ai_secrets);
            wackops_ai::credentials::load_secret_async(secrets, "p".into())
                .await
                .unwrap()
                .is_some()
        };
        let first = ai_profile("http://127.0.0.1:11434/v1");
        engine.save_ai_profile(first).await.unwrap();
        let key = "sk-first-server-1234".to_string();
        engine.set_ai_profile_secret("p", key).await.unwrap();

        let same_server = ai_profile("http://127.0.0.1:11434/openai/v1");
        let saved = engine.save_ai_profile(same_server).await.unwrap();
        assert!(saved.has_api_key && stored().await);

        // As if saving the key had worked but recording it had not
        let storage = &engine.storage;
        storage
            .update_ai_profile_key_metadata("p", false, None, None)
            .unwrap();
        let other_server = ai_profile("http://127.0.0.1:8000/v1");
        let saved = engine.save_ai_profile(other_server).await.unwrap();
        assert!(!stored().await, "the key is still stored");
        assert!(!saved.has_api_key && saved.key_last4.is_none());
    }

    /// A key store that can refuse to delete, or let something else happen just before a key is read.
    #[derive(Default)]
    struct StubbornStore {
        inner: InMemorySecretStore,
        refuses: std::sync::atomic::AtomicBool,
        before_load: std::sync::Mutex<Option<Box<dyn FnOnce() + Send>>>,
        imported: std::sync::Mutex<Vec<String>>,
    }

    impl SecretStore for StubbornStore {
        fn store_secret(
            &self,
            id: &str,
            secret: &wackops_ai::credentials::ApiKeySecret,
        ) -> Result<(), wackops_ai::AiError> {
            self.inner.store_secret(id, secret)
        }
        fn load_secret(
            &self,
            id: &str,
        ) -> Result<Option<wackops_ai::credentials::ApiKeySecret>, wackops_ai::AiError> {
            if let Some(happens) = self.before_load.lock().unwrap().take() {
                happens();
            }
            self.inner.load_secret(id)
        }
        fn delete_secret(&self, id: &str) -> Result<(), wackops_ai::AiError> {
            if self.refuses.load(std::sync::atomic::Ordering::SeqCst) {
                return Err(wackops_ai::AiError::Credential("locked".into()));
            }
            self.inner.delete_secret(id)
        }
        fn import_legacy_secret(&self, id: &str) -> Result<bool, wackops_ai::AiError> {
            self.imported.lock().unwrap().push(id.into());
            Ok(true)
        }
    }

    #[tokio::test]
    async fn ai_key_never_outlives_its_profile() {
        let tmp = std::env::temp_dir().join(format!("wackops-test-{}", Uuid::new_v4()));
        let store = Arc::new(StubbornStore::default());
        let secrets: Arc<dyn SecretStore> = store.clone();
        let engine =
            WackOpsEngine::new_with_secret_store("test", AppPaths::from_root(&tmp), secrets);
        let has_key = || store.load_secret("p").unwrap().is_some();
        let url = "http://127.0.0.1:11434/v1";
        engine.save_ai_profile(ai_profile(url)).await.unwrap();
        let key = "sk-first-server-1234".to_string();
        engine.set_ai_profile_secret("p", key).await.unwrap();

        store
            .refuses
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let refused = engine.delete_ai_profile("p").await.unwrap_err();
        assert_eq!(refused.code, "AI_CREDENTIAL_ERROR");
        assert!(engine.list_ai_profiles()[0].has_api_key && has_key());

        store
            .refuses
            .store(false, std::sync::atomic::Ordering::SeqCst);
        engine.delete_ai_profile("p").await.unwrap();
        assert!(engine.list_ai_profiles().is_empty() && !has_key());

        // A key left behind by an older version does not come back with the ID
        let old = wackops_ai::credentials::ApiKeySecret::new("sk-left-behind-1234".into());
        store.store_secret("p", &old.unwrap()).unwrap();
        engine.save_ai_profile(ai_profile(url)).await.unwrap();
        assert!(!has_key());
    }

    /// Like a Linux computer without a keyring.
    struct NoKeyStore;

    impl SecretStore for NoKeyStore {
        fn store_secret(
            &self,
            _: &str,
            _: &wackops_ai::credentials::ApiKeySecret,
        ) -> Result<(), wackops_ai::AiError> {
            Err(wackops_ai::AiError::Credential("no keyring".into()))
        }
        fn load_secret(
            &self,
            _: &str,
        ) -> Result<Option<wackops_ai::credentials::ApiKeySecret>, wackops_ai::AiError> {
            Err(wackops_ai::AiError::Credential("no keyring".into()))
        }
        fn delete_secret(&self, _: &str) -> Result<(), wackops_ai::AiError> {
            Err(wackops_ai::AiError::Credential("no keyring".into()))
        }
    }

    #[tokio::test]
    async fn ai_without_a_key_works_without_a_key_store() {
        let tmp = std::env::temp_dir().join(format!("wackops-test-{}", Uuid::new_v4()));
        let paths = AppPaths::from_root(&tmp);
        let engine = WackOpsEngine::new_with_secret_store("test", paths, Arc::new(NoKeyStore));
        for url in ["http://127.0.0.1:11434/v1", "http://127.0.0.1:8000/v1"] {
            engine.save_ai_profile(ai_profile(url)).await.unwrap();
            assert!(engine.ai_profile_with_key("p").await.unwrap().1.is_none());
        }
        let key = "sk-this-server-1234".to_string();
        let refused = engine.set_ai_profile_secret("p", key).await.unwrap_err();
        assert_eq!(refused.code, "AI_CREDENTIAL_ERROR");
        assert!(!engine.list_ai_profiles()[0].has_api_key);
        engine.delete_ai_profile("p").await.unwrap();
        assert!(engine.list_ai_profiles().is_empty());
    }

    #[tokio::test]
    async fn an_ai_key_that_its_profile_does_not_know_is_not_used() {
        let tmp = std::env::temp_dir().join(format!("wackops-test-{}", Uuid::new_v4()));
        let store = Arc::new(InMemorySecretStore::new());
        let engine =
            WackOpsEngine::new_with_secret_store("test", AppPaths::from_root(&tmp), store.clone());
        let profile = ai_profile("http://127.0.0.1:11434/v1");
        engine.save_ai_profile(profile).await.unwrap();
        let left_behind = wackops_ai::credentials::ApiKeySecret::new("sk-other-server".into());
        store.store_secret("p", &left_behind.unwrap()).unwrap();
        assert!(engine.ai_profile_with_key("p").await.unwrap().1.is_none());

        let key = "sk-this-server-1234".to_string();
        engine.set_ai_profile_secret("p", key).await.unwrap();
        assert!(engine.ai_profile_with_key("p").await.unwrap().1.is_some());

        // Removed with a tool of the operating system
        store.delete_secret("p").unwrap();
        let missing = engine.ai_profile_with_key("p").await.unwrap_err();
        assert_eq!(missing.code, "AI_KEY_MISSING");
    }

    #[test]
    fn a_database_that_cannot_be_opened_is_reported() {
        let root = std::env::temp_dir().join(format!("wackops-test-{}", Uuid::new_v4()));
        let paths = AppPaths::from_root(&root);
        let start = || {
            let secrets = Arc::new(InMemorySecretStore::new());
            WackOpsEngine::new_with_secret_store("test", paths.clone(), secrets)
        };
        assert!(start().storage_problem().is_none());

        let database = paths.data_dir.join("wackops.db");
        std::fs::write(&database, vec![b'x'; 4096]).unwrap();
        let problem = start().storage_problem().unwrap();
        assert_eq!(problem.database_path, database.display().to_string());
        assert!(
            problem.reason.contains("not a database"),
            "{}",
            problem.reason
        );

        std::fs::create_dir_all(&paths.legacy_data_dir).unwrap();
        let legacy = paths.legacy_data_dir.join("isakoso.db");
        std::fs::rename(&database, &legacy).unwrap();
        let problem = start().storage_problem().unwrap();
        assert_eq!(problem.database_path, legacy.display().to_string());

        std::fs::remove_file(&legacy).unwrap();
        assert!(start().storage_problem().is_none());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn only_the_first_start_after_the_rename_copies_data_and_keys() {
        let root = std::env::temp_dir().join(format!("wackops-test-{}", Uuid::new_v4()));
        let mut paths = AppPaths::from_root(&root);
        let new_dir = std::mem::replace(&mut paths.data_dir, paths.legacy_data_dir.clone());
        let keys = Arc::new(StubbornStore::default());
        let start = |paths: &AppPaths| {
            WackOpsEngine::new_with_secret_store("test", paths.clone(), keys.clone())
        };

        let old = start(&paths);
        let profile = ai_profile("http://127.0.0.1:11434/v1");
        old.save_ai_profile(profile).await.unwrap();
        let key = "sk-first-server-1234".to_string();
        old.set_ai_profile_secret("p", key).await.unwrap();
        old.save_preferences(UserPreferences {
            zoom_percent: 130,
            ..Default::default()
        })
        .unwrap();
        drop(old);
        let dir = &paths.legacy_data_dir;
        std::fs::rename(dir.join("wackops.db"), dir.join("isakoso.db")).unwrap();
        paths.data_dir = new_dir;

        for _ in 0..2 {
            let engine = start(&paths);
            assert_eq!(engine.load_preferences().zoom_percent, 130);
            assert_eq!(engine.list_ai_profiles().len(), 1);
            assert_eq!(*keys.imported.lock().unwrap(), ["p"]);
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn new_ai_key_is_not_sent_to_the_old_server_if_the_profile_moves_meanwhile() {
        let tmp = std::env::temp_dir().join(format!("wackops-test-{}", Uuid::new_v4()));
        let store = Arc::new(StubbornStore::default());
        let secrets: Arc<dyn SecretStore> = store.clone();
        let engine =
            WackOpsEngine::new_with_secret_store("test", AppPaths::from_root(&tmp), secrets);
        engine.enable_demo_mode().await;
        let ctx = ContextId::new(DEMO_CTX_PRIMARY);
        let (generation, _, _) = engine.select_context(ctx.clone()).await;
        let old_server = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let old_url = format!("http://{}/v1", old_server.local_addr().unwrap());

        for request in ["test", "models", "prompt"] {
            engine.save_ai_profile(ai_profile(&old_url)).await.unwrap();
            let key = "sk-old-server-1234".to_string();
            let old = engine.set_ai_profile_secret("p", key).await.unwrap();
            let manifest = prepare_prompt(&engine, &ctx, generation).await;
            let (storage, keys) = (Arc::clone(&engine.storage), store.clone());
            *store.before_load.lock().unwrap() = Some(Box::new(move || {
                let moved = wackops_domain::AiProviderProfile {
                    base_url: "http://127.0.0.1:8000/v1".into(),
                    updated_at: Utc::now(),
                    ..old
                };
                storage.upsert_ai_profile(&moved).unwrap();
                let key = wackops_ai::credentials::ApiKeySecret::new("sk-new-server".into());
                keys.store_secret("p", &key.unwrap()).unwrap();
            }));
            let error = match request {
                "test" => engine.test_ai_connection("p").await.err(),
                "models" => engine.list_ai_models("p").await.err(),
                _ => engine
                    .send_ai_prompt(&manifest.manifest_id, |_| {})
                    .await
                    .err(),
            };
            assert_eq!(error.expect(request).code, "AI_PROFILE_CHANGED");
        }
        let contact = tokio::time::timeout(Duration::from_millis(200), old_server.accept()).await;
        assert!(contact.is_err(), "the old server was contacted");
    }

    #[tokio::test]
    async fn reviewed_ai_prompt_only_goes_to_the_endpoint_it_was_reviewed_for() {
        let engine = WackOpsEngine::new_for_test();
        engine.enable_demo_mode().await;
        let ctx = ContextId::new(DEMO_CTX_PRIMARY);
        let (generation, _, _) = engine.select_context(ctx.clone()).await;
        let reviewed = ai_profile("http://127.0.0.1:11434/v1");
        engine.save_ai_profile(reviewed).await.unwrap();
        let manifest = prepare_prompt(&engine, &ctx, generation).await;

        assert_eq!(manifest.endpoint_host, "127.0.0.1:11434");

        let moved = ai_profile("http://127.0.0.1:8000/v1");
        engine.save_ai_profile(moved).await.unwrap();
        let sent = engine.send_ai_prompt(&manifest.manifest_id, |_| {}).await;
        assert_eq!(sent.unwrap_err().code, "AI_ENDPOINT_CHANGED");
    }

    /// Sends a prompt to a server that answers with `body`, and returns the final event and the
    /// recorded activity.
    async fn ask_ai(body: &'static str) -> (wackops_domain::AiStreamPayload, ActivityEntry) {
        use tokio::io::AsyncWriteExt;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\r\n",
                body.len()
            );
            let _ = socket.read(&mut [0u8; 4096]).await;
            socket.write_all((head + body).as_bytes()).await.unwrap();
            while socket.read(&mut [0u8; 4096]).await.is_ok_and(|n| n > 0) {}
        });

        let engine = WackOpsEngine::new_for_test();
        engine.enable_demo_mode().await;
        let ctx = ContextId::new(DEMO_CTX_PRIMARY);
        let (generation, _, _) = engine.select_context(ctx.clone()).await;
        engine.save_ai_profile(ai_profile(&url)).await.unwrap();
        let manifest = prepare_prompt(&engine, &ctx, generation).await;

        let (events, mut received) = tokio::sync::mpsc::unbounded_channel();
        let emit = move |event: wackops_domain::AiStreamEnvelope| {
            let _ = events.send(event.payload);
        };
        engine
            .send_ai_prompt(&manifest.manifest_id, emit)
            .await
            .unwrap();
        let mut last = None;
        while let Some(event) = received.recv().await {
            last = Some(event);
        }
        let activity = engine.list_activity(Some(ctx.as_str()), 1).remove(0);
        (last.unwrap(), activity)
    }

    #[tokio::test]
    async fn a_draft_has_the_real_value_of_a_placeholder_that_is_no_valid_yaml() {
        let (last, _) = ask_ai(concat!(
            r#"data: {"choices":[{"delta":{"content":"Set it.\n```yaml\napiVersion: v1\nkind: Node\nmetadata:\n  name: w\nspec:\n  podCIDR: [IP_1]/32\n```"},"finish_reason":"stop"}]}"#,
            "\n\n"
        ))
        .await;
        let wackops_domain::AiStreamPayload::Completed { result, .. } = last else {
            panic!("{last:?}");
        };
        assert!(result.raw_markdown.contains("podCIDR: [IP_1]/32"));
        let draft = serde_json::to_string(&result.drafts).unwrap();
        assert!(draft.contains("podCIDR: 10.0.0.7/32"), "{draft}");
    }

    #[tokio::test]
    async fn only_a_finished_ai_answer_is_recorded_as_succeeded() {
        use wackops_domain::{AiAnswerEnd, AiStreamPayload};
        for (body, outcome, expected) in [
            (
                "data: {\"choices\":[{\"delta\":{\"content\":\"The pod is\"},\"finish_reason\":\"stop\"}]}\n\n",
                "succeeded",
                AiAnswerEnd::Finished,
            ),
            (
                "data: {\"choices\":[{\"delta\":{\"content\":\"The pod is\"}}]}\n\ndata: [DONE]\n\n",
                "succeeded",
                AiAnswerEnd::Finished,
            ),
            (
                "data: {\"choices\":[{\"delta\":{\"content\":\"The pod is\"},\"finish_reason\":\"length\"}]}\n\ndata: [DONE]\n\n",
                "partial",
                AiAnswerEnd::TokenLimit,
            ),
            (
                "data: {\"choices\":[{\"delta\":{\"content\":\"The pod is\"},\"finish_reason\":\"content_filter\"}]}\n\ndata: [DONE]\n\n",
                "partial",
                AiAnswerEnd::ContentFilter,
            ),
            (
                "data: {\"choices\":[{\"delta\":{\"content\":\"The pod is\"},\"finish_reason\":\"length\"}]}\n\ndata: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n",
                "partial",
                AiAnswerEnd::TokenLimit,
            ),
            (
                "data: {\"choices\":[{\"delta\":{\"content\":\"The pod is\"},\"finish_reason\":\"\"}]}\n\ndata: [DONE]",
                "succeeded",
                AiAnswerEnd::Finished,
            ),
            // A plain JSON reply is complete if it can be parsed
            (
                "{\"choices\":[{\"message\":{\"content\":\"The pod is\"}}]}\n",
                "succeeded",
                AiAnswerEnd::Finished,
            ),
            // The connection closes before the server says that it is done
            (
                "data: {\"choices\":[{\"delta\":{\"content\":\"The pod is\"}}]}\n\n",
                "partial",
                AiAnswerEnd::Interrupted,
            ),
        ] {
            let (last, activity) = ask_ai(body).await;
            assert!(
                matches!(last, AiStreamPayload::Completed { end, .. } if end == expected),
                "{last:?}"
            );
            assert_eq!(activity.outcome, outcome, "{body}");
            assert_eq!(activity.error_message.is_some(), outcome == "partial");
            let details = activity.ai.unwrap();
            assert_eq!(details.end, Some(expected));
            assert_eq!(details.citations, Some(0));
        }
    }

    #[tokio::test]
    async fn tokens_are_recorded_when_the_model_gives_no_answer() {
        let (_, activity) = ask_ai(
            "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"length\"}],\"usage\":{\"prompt_tokens\":4023,\"completion_tokens\":1536,\"total_tokens\":5559}}\n\ndata: [DONE]\n\n",
        )
        .await;
        assert_eq!(activity.outcome, "failed");
        let usage = activity.ai.unwrap().usage.unwrap();
        assert_eq!(usage.completion_tokens, Some(1536));
        assert!(activity.summary.contains("5559 tokens"));
    }

    #[tokio::test]
    async fn text_from_the_ai_server_is_shown_but_not_recorded() {
        let (last, activity) =
            ask_ai("data: {\"error\":{\"message\":\"invalid input: Is it healthy?\"}}\n\n").await;
        let wackops_domain::AiStreamPayload::Error { error, .. } = last else {
            panic!("{last:?}");
        };
        assert!(error.message.contains("Is it healthy?"));
        let recorded = serde_json::to_string(&activity).unwrap();
        assert!(!recorded.contains("Is it healthy?"), "{recorded}");
        assert!(!error.message.contains("502"), "no status was sent");
        assert_eq!(
            activity.error_message.as_deref(),
            Some("The AI server reported an error while answering.")
        );
    }

    #[tokio::test]
    async fn too_large_ai_request_has_a_status_only_if_the_server_sent_one() {
        let (last, activity) = ask_ai(
            "data: {\"error\":{\"message\":\"too long\",\"code\":\"context_length_exceeded\"}}\n\n",
        )
        .await;
        let wackops_domain::AiStreamPayload::Error { error, .. } = last else {
            panic!("{last:?}");
        };
        assert_eq!(error.code, "AI_CONTEXT_TOO_LARGE");
        assert!(!error.message.contains("400"), "{}", error.message);
        assert_eq!(
            activity.error_message.as_deref(),
            Some("The request was too large for the model.")
        );
    }

    #[tokio::test]
    async fn a_cancelled_ai_request_records_what_was_sent() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let engine = WackOpsEngine::new_for_test();
        engine.enable_demo_mode().await;
        let ctx = ContextId::new(DEMO_CTX_PRIMARY);
        let (generation, _, _) = engine.select_context(ctx.clone()).await;
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        engine.save_ai_profile(ai_profile(&url)).await.unwrap();
        let mut settings = engine.get_ai_settings();
        settings.enabled = true;
        engine.save_ai_settings(settings).unwrap();
        let pods = engine
            .list_resources(
                &ctx,
                generation,
                "pods",
                Some("v1"),
                &NamespaceScope::AllNamespaces,
            )
            .await;
        let target = pods.data.unwrap()[0].resource_ref.clone();
        let attachment = |target| wackops_domain::AiAttachmentSpec::ResourceSummary { target };
        let manifest = engine
            .prepare_ai_prompt(wackops_domain::PrepareAiPromptRequest {
                context_id: ctx.clone(),
                generation,
                task_kind: wackops_domain::AiTaskKind::AskQuestion,
                profile_id: None,
                user_prompt: "Is it healthy? It calls 10.0.0.7 and db.shop.svc.".into(),
                attachments: vec![attachment(target.clone())],
                disabled_attachment_ids: Vec::new(),
                scrub_network_and_pii: None,
                max_context_tokens: None,
            })
            .await
            .unwrap();

        // The real names are only for the screen
        let hidden = |placeholder: &str, value: &str| {
            let is = |n: &&wackops_domain::HiddenName| n.placeholder == placeholder;
            manifest.hidden_names.iter().find(is).unwrap().value == value
        };
        assert!(hidden("[IP_1]", "10.0.0.7") && hidden("[HOST_1]", "db.shop.svc"));
        {
            let staged = engine.staged_manifests.read().await;
            let bundle = &staged[&manifest.manifest_id].bundle;
            let sent = format!("{}{}", bundle.system_prompt, bundle.user_message);
            assert!(sent.contains("It calls [IP_1] and [HOST_1]."));
            for name in &manifest.hidden_names {
                assert!(!sent.contains(&name.value), "{}", name.placeholder);
            }
        }

        let (events, mut received) = tokio::sync::mpsc::unbounded_channel();
        let emit = move |event: wackops_domain::AiStreamEnvelope| {
            let _ = events.send(event.payload);
        };
        let stream = engine
            .send_ai_prompt(&manifest.manifest_id, emit)
            .await
            .unwrap();
        let _connection = listener.accept().await.unwrap();
        engine.cancel_ai_analysis(&stream).await;
        while received.recv().await.is_some() {}

        let activity = engine.list_activity(Some(ctx.as_str()), 1).remove(0);
        assert_eq!(activity.outcome, "cancelled");
        let details = activity.ai.unwrap();
        let about = format!("{}/{}", target.kind, target.name);
        assert_eq!(details.target, Some(about));
        assert_eq!(details.attachment_kinds, ["summary"]);
        assert_eq!(details.context_bytes, manifest.total_bytes);
        assert!(details.pseudonymized && details.end.is_none() && details.usage.is_none());
    }

    #[tokio::test]
    async fn blocked_or_interrupted_ai_answers_without_text_say_why() {
        for (body, reason) in [
            (
                "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"content_filter\"}]}\n\ndata: [DONE]\n\n",
                "content filter",
            ),
            (": waiting\n\n", "stopped before"),
        ] {
            let (last, activity) = ask_ai(body).await;
            let wackops_domain::AiStreamPayload::Error { error, .. } = last else {
                panic!("{last:?}");
            };
            assert!(error.message.contains(reason), "{}", error.message);
            assert!(activity.ai.unwrap().end.is_some());
            assert_eq!(activity.outcome, "failed");
        }
    }
}
