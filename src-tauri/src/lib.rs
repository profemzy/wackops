#[cfg(unix)]
mod login_env;

use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;
use tauri::ipc::Channel;
use tauri::{Manager, State};
use wackops_diagnostics::AppPaths;
use wackops_domain::{
    ActionExecutionResult, ActionPreview, ActivityEntry, AiConnectionTestResult,
    AiContextEgressPolicy, AiContextPolicyEntry, AiModelsResult, AiProviderProfile,
    AiProviderProfileInput, AiSettings, AiStreamEnvelope, ApiResourceDescriptor, BlastRadius,
    ContextId, ContextInfo, DependencyGraph, DiagnosticsReport, ErrorDetail, EventSummary,
    Generation, GpuDetails, GpuLive, GpuOverview, HelmListResult, HelmReleaseSummary,
    HelmRevisionDiff, HomeOverview, IncidentReport, LogBatch, LogLine, MutationRequest,
    NamespaceScope, PortForwardInfo, PrepareAiPromptRequest, PreparedPromptManifest,
    ProjectDefinition, RbacCheckRequest, RbacCheckResult, ResourceDetail, ResourceRef,
    ResourceSummary, ScopedResponse, SearchResultItem, SimulatedChange, StorageProblem,
    UserPreferences, WriteModeState,
};
use wackops_engine::WackOpsEngine;

struct AppState {
    engine: Arc<WackOpsEngine>,
    started_at: Instant,
}

#[tauri::command]
fn set_zoom_level(window: tauri::WebviewWindow, zoom_percent: u32) -> Result<u32, String> {
    let clamped = zoom_percent.clamp(80, 200);
    window
        .set_zoom(f64::from(clamped) / 100.0)
        .map_err(|e| e.to_string())?;
    Ok(clamped)
}

#[tauri::command]
async fn get_startup_metrics(state: State<'_, AppState>) -> Result<u64, String> {
    Ok(state.started_at.elapsed().as_millis() as u64)
}

#[tauri::command]
async fn get_storage_problem(state: State<'_, AppState>) -> Result<Option<StorageProblem>, String> {
    Ok(state.engine.storage_problem())
}

#[tauri::command]
async fn list_contexts(state: State<'_, AppState>) -> Result<Vec<ContextInfo>, String> {
    Ok(state.engine.reload_kubeconfigs().await)
}

#[tauri::command]
async fn enable_demo_mode(state: State<'_, AppState>) -> Result<Vec<ContextInfo>, String> {
    Ok(state.engine.enable_demo_mode().await)
}

#[tauri::command]
async fn set_demo_offline(
    state: State<'_, AppState>,
    context_id: ContextId,
    offline: bool,
) -> Result<ContextInfo, String> {
    state.engine.set_demo_offline(&context_id, offline).await
}

#[tauri::command]
async fn select_context(
    state: State<'_, AppState>,
    context_id: ContextId,
) -> Result<(Generation, Option<ContextInfo>, WriteModeState), String> {
    Ok(state.engine.select_context(context_id).await)
}

#[tauri::command]
async fn set_namespace_scope(
    state: State<'_, AppState>,
    scope: NamespaceScope,
) -> Result<Generation, String> {
    Ok(state.engine.set_namespace_scope(scope).await)
}

#[tauri::command]
async fn sync_context(
    state: State<'_, AppState>,
    context_id: ContextId,
) -> Result<ScopedResponse<ContextInfo>, String> {
    Ok(state.engine.sync_context(&context_id).await)
}

#[tauri::command]
async fn list_namespaces(
    state: State<'_, AppState>,
    context_id: ContextId,
    generation: Generation,
) -> Result<ScopedResponse<Vec<String>>, String> {
    Ok(state
        .engine
        .list_namespaces_for_context(&context_id, generation)
        .await)
}

#[tauri::command]
async fn list_api_resources(
    state: State<'_, AppState>,
    context_id: ContextId,
    generation: Generation,
) -> Result<ScopedResponse<Vec<ApiResourceDescriptor>>, String> {
    Ok(state
        .engine
        .list_api_resources(&context_id, generation)
        .await)
}

#[tauri::command]
async fn list_resources(
    state: State<'_, AppState>,
    context_id: ContextId,
    generation: Generation,
    plural: String,
    api_version: Option<String>,
    scope: NamespaceScope,
) -> Result<ScopedResponse<Vec<ResourceSummary>>, String> {
    Ok(state
        .engine
        .list_resources(
            &context_id,
            generation,
            &plural,
            api_version.as_deref(),
            &scope,
        )
        .await)
}

#[tauri::command]
async fn get_resource_detail(
    state: State<'_, AppState>,
    target: ResourceRef,
    generation: Generation,
) -> Result<ScopedResponse<ResourceDetail>, String> {
    Ok(state.engine.get_detail(&target, generation).await)
}

#[tauri::command]
async fn reveal_secret(
    state: State<'_, AppState>,
    context_id: ContextId,
    namespace: String,
    secret_name: String,
    key: String,
) -> Result<String, ErrorDetail> {
    state
        .engine
        .reveal_secret(&context_id, &namespace, &secret_name, &key)
        .await
}

#[tauri::command]
async fn list_events(
    state: State<'_, AppState>,
    context_id: ContextId,
    generation: Generation,
    scope: NamespaceScope,
) -> Result<ScopedResponse<Vec<EventSummary>>, String> {
    Ok(state
        .engine
        .list_events_scoped(&context_id, generation, &scope)
        .await)
}

#[tauri::command]
async fn list_helm_releases(
    state: State<'_, AppState>,
    context_id: ContextId,
    generation: Generation,
    scope: NamespaceScope,
) -> Result<ScopedResponse<HelmListResult>, String> {
    Ok(state
        .engine
        .list_helm_scoped(&context_id, generation, &scope)
        .await)
}

#[tauri::command]
async fn list_helm_revisions(
    state: State<'_, AppState>,
    context_id: ContextId,
    namespace: String,
    release_name: String,
) -> Result<Vec<HelmReleaseSummary>, ErrorDetail> {
    state
        .engine
        .list_helm_revisions(&context_id, &namespace, &release_name)
        .await
}

#[tauri::command]
async fn diff_helm_revisions(
    state: State<'_, AppState>,
    context_id: ContextId,
    namespace: String,
    release_name: String,
    from_revision: i32,
    to_revision: i32,
) -> Result<HelmRevisionDiff, ErrorDetail> {
    state
        .engine
        .diff_helm_release_revisions(&context_id, &namespace, &release_name, from_revision, to_revision)
        .await
}

#[tauri::command]
async fn get_home_overview(
    state: State<'_, AppState>,
    context_id: ContextId,
    generation: Generation,
    scope: NamespaceScope,
) -> Result<HomeOverview, String> {
    Ok(state
        .engine
        .build_home_overview(&context_id, generation, &scope)
        .await)
}

#[tauri::command]
async fn get_dependency_graph(
    state: State<'_, AppState>,
    context_id: ContextId,
    generation: Generation,
    scope: NamespaceScope,
) -> Result<ScopedResponse<DependencyGraph>, String> {
    Ok(state
        .engine
        .get_dependency_graph(&context_id, generation, &scope)
        .await)
}

#[tauri::command]
async fn get_incidents(
    state: State<'_, AppState>,
    context_id: ContextId,
    generation: Generation,
    scope: NamespaceScope,
) -> Result<ScopedResponse<IncidentReport>, String> {
    Ok(state
        .engine
        .get_incidents(&context_id, generation, &scope)
        .await)
}

#[tauri::command]
async fn get_gpu_overview(
    state: State<'_, AppState>,
    context_id: ContextId,
    generation: Generation,
    scope: NamespaceScope,
) -> Result<ScopedResponse<GpuOverview>, String> {
    Ok(state
        .engine
        .get_gpu_overview(&context_id, generation, &scope)
        .await)
}

#[tauri::command]
async fn get_gpu_details(
    state: State<'_, AppState>,
    target: ResourceRef,
    generation: Generation,
) -> Result<ScopedResponse<GpuDetails>, String> {
    Ok(state.engine.get_gpu_details(&target, generation).await)
}

#[tauri::command]
async fn get_gpu_live(
    state: State<'_, AppState>,
    context_id: ContextId,
    generation: Generation,
    node: Option<String>,
) -> Result<ScopedResponse<GpuLive>, String> {
    Ok(state
        .engine
        .get_gpu_live(&context_id, generation, node.as_deref())
        .await)
}

#[tauri::command]
async fn set_gpu_live(
    state: State<'_, AppState>,
    context_id: ContextId,
    enabled: bool,
) -> Result<(), String> {
    state.engine.set_gpu_live(&context_id, enabled)
}

#[tauri::command]
async fn check_rbac(
    state: State<'_, AppState>,
    request: RbacCheckRequest,
) -> Result<RbacCheckResult, String> {
    Ok(state.engine.check_rbac_access(request).await)
}

#[tauri::command]
async fn set_write_mode(
    state: State<'_, AppState>,
    context_id: ContextId,
    enabled: bool,
    reason: Option<String>,
) -> Result<WriteModeState, String> {
    Ok(state
        .engine
        .set_write_mode(context_id, enabled, reason)
        .await)
}

#[tauri::command]
async fn get_write_mode(
    state: State<'_, AppState>,
    context_id: ContextId,
) -> Result<WriteModeState, String> {
    Ok(state.engine.get_write_mode(&context_id).await)
}

#[tauri::command]
async fn preview_mutation(
    state: State<'_, AppState>,
    request: MutationRequest,
) -> Result<ActionPreview, ErrorDetail> {
    state.engine.preview_action(request).await
}

#[tauri::command]
async fn get_blast_radius(
    state: State<'_, AppState>,
    preview_id: String,
) -> Result<Option<BlastRadius>, ErrorDetail> {
    state.engine.get_blast_radius(&preview_id).await
}

#[tauri::command]
async fn simulate_change(
    state: State<'_, AppState>,
    target: ResourceRef,
    change: SimulatedChange,
) -> Result<Option<BlastRadius>, ErrorDetail> {
    state.engine.simulate_change(&target, change).await
}

#[tauri::command]
async fn execute_mutation(
    state: State<'_, AppState>,
    request: MutationRequest,
    confirmation_text: Option<String>,
) -> Result<ActionExecutionResult, String> {
    Ok(state
        .engine
        .execute_action(request, confirmation_text)
        .await)
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
async fn fetch_pod_logs(
    state: State<'_, AppState>,
    context_id: ContextId,
    namespace: String,
    pod_name: String,
    container: Option<String>,
    previous: bool,
    timestamps: bool,
    tail_lines: i64,
) -> Result<Vec<LogLine>, ErrorDetail> {
    state
        .engine
        .fetch_logs(
            &context_id,
            &namespace,
            &pod_name,
            container,
            previous,
            timestamps,
            tail_lines,
        )
        .await
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
async fn start_log_stream(
    state: State<'_, AppState>,
    context_id: ContextId,
    generation: Generation,
    namespace: String,
    pod_name: String,
    container: Option<String>,
    previous: bool,
    timestamps: bool,
    tail_lines: i64,
    on_batch: Channel<LogBatch>,
) -> Result<String, ErrorDetail> {
    state
        .engine
        .start_log_stream(
            context_id,
            generation,
            namespace,
            pod_name,
            container,
            previous,
            timestamps,
            tail_lines,
            move |batch| {
                let _ = on_batch.send(batch);
            },
        )
        .await
}

#[tauri::command]
async fn stop_log_stream(state: State<'_, AppState>, stream_id: String) -> Result<(), String> {
    state.engine.stop_log_stream(&stream_id).await;
    Ok(())
}

#[tauri::command]
async fn exec_pod_command(
    state: State<'_, AppState>,
    context_id: ContextId,
    namespace: String,
    pod_name: String,
    container: Option<String>,
    command: Vec<String>,
) -> Result<String, ErrorDetail> {
    state
        .engine
        .exec_pod_command(&context_id, &namespace, &pod_name, container, command)
        .await
}

#[tauri::command]
async fn start_port_forward(
    state: State<'_, AppState>,
    context_id: ContextId,
    namespace: String,
    pod_name: String,
    remote_port: u16,
    local_port: u16,
) -> Result<PortForwardInfo, ErrorDetail> {
    state
        .engine
        .start_port_forward(context_id, namespace, pod_name, remote_port, local_port)
        .await
}

#[tauri::command]
async fn stop_port_forward(state: State<'_, AppState>, id: String) -> Result<(), String> {
    state.engine.stop_port_forward(&id).await;
    Ok(())
}

#[tauri::command]
async fn list_port_forwards(state: State<'_, AppState>) -> Result<Vec<PortForwardInfo>, String> {
    Ok(state.engine.list_port_forwards().await)
}

#[tauri::command]
async fn search_palette(
    state: State<'_, AppState>,
    context_id: Option<ContextId>,
    scope: NamespaceScope,
    query: String,
    limit: usize,
) -> Result<Vec<SearchResultItem>, String> {
    Ok(state
        .engine
        .search_command_palette(context_id.as_ref(), &scope, &query, limit)
        .await)
}

#[tauri::command]
async fn list_activity(
    state: State<'_, AppState>,
    context_id: Option<String>,
    limit: usize,
) -> Result<Vec<ActivityEntry>, String> {
    Ok(state.engine.list_activity(context_id.as_deref(), limit))
}

#[tauri::command]
async fn list_projects(state: State<'_, AppState>) -> Result<Vec<ProjectDefinition>, String> {
    Ok(state.engine.list_projects())
}

#[tauri::command]
async fn save_project(
    state: State<'_, AppState>,
    project: ProjectDefinition,
) -> Result<ProjectDefinition, String> {
    state.engine.save_project(project)
}

#[tauri::command]
async fn delete_project(state: State<'_, AppState>, project_id: String) -> Result<(), String> {
    state.engine.delete_project(&project_id)
}

#[tauri::command]
async fn load_preferences(state: State<'_, AppState>) -> Result<UserPreferences, String> {
    Ok(state.engine.load_preferences())
}

#[tauri::command]
async fn save_preferences(
    state: State<'_, AppState>,
    preferences: UserPreferences,
) -> Result<UserPreferences, String> {
    state.engine.save_preferences(preferences)
}

#[tauri::command]
async fn get_diagnostics_report(state: State<'_, AppState>) -> Result<DiagnosticsReport, String> {
    Ok(state.engine.diagnostics_report().await)
}

#[tauri::command]
async fn export_diagnostics_bundle(state: State<'_, AppState>) -> Result<String, String> {
    state.engine.export_diagnostics_bundle(None).await
}

// ============================================================================
// Optional OpenAI-Compatible AI Assistant Commands (ADR 0003)
// ============================================================================

#[tauri::command]
async fn get_ai_settings(state: State<'_, AppState>) -> Result<AiSettings, String> {
    Ok(state.engine.get_ai_settings())
}

#[tauri::command]
async fn save_ai_settings(
    state: State<'_, AppState>,
    settings: AiSettings,
) -> Result<AiSettings, String> {
    state.engine.save_ai_settings(settings)
}

#[tauri::command]
async fn list_ai_profiles(state: State<'_, AppState>) -> Result<Vec<AiProviderProfile>, String> {
    Ok(state.engine.list_ai_profiles())
}

#[tauri::command]
async fn save_ai_profile(
    state: State<'_, AppState>,
    profile: AiProviderProfileInput,
) -> Result<AiProviderProfile, ErrorDetail> {
    state.engine.save_ai_profile(profile).await
}

#[tauri::command]
async fn delete_ai_profile(
    state: State<'_, AppState>,
    profile_id: String,
) -> Result<(), ErrorDetail> {
    state.engine.delete_ai_profile(&profile_id).await
}

#[tauri::command]
async fn set_ai_profile_secret(
    state: State<'_, AppState>,
    profile_id: String,
    api_key: String,
) -> Result<AiProviderProfile, ErrorDetail> {
    state
        .engine
        .set_ai_profile_secret(&profile_id, api_key)
        .await
}

#[tauri::command]
async fn clear_ai_profile_secret(
    state: State<'_, AppState>,
    profile_id: String,
) -> Result<AiProviderProfile, ErrorDetail> {
    state.engine.clear_ai_profile_secret(&profile_id).await
}

#[tauri::command]
async fn list_ai_context_policies(
    state: State<'_, AppState>,
) -> Result<Vec<AiContextPolicyEntry>, String> {
    Ok(state.engine.list_ai_context_policies())
}

#[tauri::command]
async fn set_ai_context_policy(
    state: State<'_, AppState>,
    context_id: ContextId,
    policy: AiContextEgressPolicy,
    scrub_network_and_pii_override: Option<bool>,
) -> Result<AiContextPolicyEntry, String> {
    state
        .engine
        .set_ai_context_policy(context_id, policy, scrub_network_and_pii_override)
}

#[tauri::command]
async fn test_ai_connection(
    state: State<'_, AppState>,
    profile_id: String,
) -> Result<AiConnectionTestResult, ErrorDetail> {
    state.engine.test_ai_connection(&profile_id).await
}

#[tauri::command]
async fn list_ai_models(
    state: State<'_, AppState>,
    profile_id: String,
) -> Result<AiModelsResult, ErrorDetail> {
    state.engine.list_ai_models(&profile_id).await
}

#[tauri::command]
async fn prepare_ai_prompt(
    state: State<'_, AppState>,
    request: PrepareAiPromptRequest,
) -> Result<PreparedPromptManifest, ErrorDetail> {
    state.engine.prepare_ai_prompt(request).await
}

#[tauri::command]
async fn send_ai_prompt(
    state: State<'_, AppState>,
    manifest_id: String,
    on_event: Channel<AiStreamEnvelope>,
) -> Result<String, ErrorDetail> {
    state
        .engine
        .send_ai_prompt(&manifest_id, move |env| {
            let _ = on_event.send(env);
        })
        .await
}

#[tauri::command]
async fn cancel_ai_analysis(state: State<'_, AppState>, stream_id: String) -> Result<(), String> {
    state.engine.cancel_ai_analysis(&stream_id).await;
    Ok(())
}

/// The WebView keeps the window layout in a folder named after the bundle ID, which changed with the
/// product name. Best effort: without it the layout starts from its defaults.
fn import_webview_storage(local_data_dir: &Path) -> std::io::Result<()> {
    let storage = Path::new("Default").join("Local Storage").join("leveldb");
    let from = local_data_dir
        .join("app.isakoso.desktop")
        .join("EBWebView")
        .join(&storage);
    let app_dir = local_data_dir.join("com.wackops.desktop");
    let to = app_dir.join("EBWebView");
    if to.exists() || !from.exists() {
        return Ok(());
    }
    // Renamed at the end, so the WebView never sees half a copy
    let partial = app_dir.join("EBWebView-import");
    let _ = fs::remove_dir_all(&partial);
    fs::create_dir_all(partial.join(&storage))?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        if entry.file_name() != "LOCK" {
            fs::copy(entry.path(), partial.join(&storage).join(entry.file_name()))?;
        }
    }
    fs::rename(partial, to)
}

pub fn run() {
    let started_at = Instant::now();
    // SAFETY: nothing has started a thread yet
    #[cfg(unix)]
    let login_env = unsafe { login_env::import() };
    wackops_ai::ensure_rustls_ring_provider();
    tracing_subscriber::fmt()
        .with_env_filter("wackops=info,warn")
        .init();

    let engine = Arc::new(WackOpsEngine::new(
        env!("CARGO_PKG_VERSION"),
        AppPaths::resolve(),
    ));
    #[cfg(unix)]
    if let Err(err) = login_env {
        engine.log_warning(
            "app",
            &format!("Could not read the environment of the login shell, so KUBECONFIG and login helpers may be missing: {err}"),
        );
    }
    if let Some(dirs) = directories::BaseDirs::new()
        && let Err(err) = import_webview_storage(dirs.data_local_dir())
    {
        engine.log_warning(
            "app",
            &format!("Could not copy the window layout from Isakoso: {err}"),
        );
    }
    let shutdown_engine = Arc::clone(&engine);

    let setup_engine = Arc::clone(&engine);

    tauri::Builder::default()
        .manage(AppState { engine, started_at })
        .invoke_handler(tauri::generate_handler![
            set_zoom_level,
            get_startup_metrics,
            get_storage_problem,
            list_contexts,
            enable_demo_mode,
            set_demo_offline,
            select_context,
            set_namespace_scope,
            sync_context,
            list_namespaces,
            list_api_resources,
            list_resources,
            get_resource_detail,
            reveal_secret,
            list_events,
            list_helm_releases,
            list_helm_revisions,
            diff_helm_revisions,
            get_home_overview,
            get_dependency_graph,
            get_incidents,
            get_gpu_overview,
            get_gpu_details,
            get_gpu_live,
            set_gpu_live,
            check_rbac,
            set_write_mode,
            get_write_mode,
            preview_mutation,
            get_blast_radius,
            simulate_change,
            execute_mutation,
            fetch_pod_logs,
            start_log_stream,
            stop_log_stream,
            exec_pod_command,
            start_port_forward,
            stop_port_forward,
            list_port_forwards,
            search_palette,
            list_activity,
            list_projects,
            save_project,
            delete_project,
            load_preferences,
            save_preferences,
            get_diagnostics_report,
            export_diagnostics_bundle,
            get_ai_settings,
            save_ai_settings,
            list_ai_profiles,
            save_ai_profile,
            delete_ai_profile,
            set_ai_profile_secret,
            clear_ai_profile_secret,
            list_ai_context_policies,
            set_ai_context_policy,
            test_ai_connection,
            list_ai_models,
            prepare_ai_prompt,
            send_ai_prompt,
            cancel_ai_analysis,
        ])
        .on_window_event(move |window, event| {
            if let tauri::WindowEvent::Destroyed = event
                && window.label() == "main"
            {
                let eng = Arc::clone(&shutdown_engine);
                tauri::async_runtime::spawn(async move {
                    eng.shutdown().await;
                });
            }
        })
        .setup(move |app| {
            if let Some(win) = app.get_webview_window("main") {
                let _ = win.set_title("WackOps - Kubernetes & AI Operations");
                let saved_zoom = setup_engine.load_preferences().zoom_percent.clamp(80, 200);
                if saved_zoom != 100 {
                    let _ = win.set_zoom(f64::from(saved_zoom) / 100.0);
                }
            }
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running WackOps desktop application");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_layout_from_before_the_rename_is_copied_once() {
        let local = std::env::temp_dir().join(format!("wackops-webview-{}", std::process::id()));
        let storage = |id: &str| {
            let profile = local.join(id).join("EBWebView").join("Default");
            profile.join("Local Storage").join("leveldb")
        };
        let (old, new) = (
            storage("app.isakoso.desktop"),
            storage("com.wackops.desktop"),
        );
        import_webview_storage(&local).unwrap();
        assert!(!new.exists(), "nothing to copy on a fresh install");

        fs::create_dir_all(&old).unwrap();
        fs::write(old.join("000003.log"), "old layout").unwrap();
        fs::write(old.join("LOCK"), "").unwrap();
        import_webview_storage(&local).unwrap();
        assert_eq!(fs::read(new.join("000003.log")).unwrap(), b"old layout");
        assert!(!new.join("LOCK").exists());

        fs::write(new.join("000003.log"), "new layout").unwrap();
        import_webview_storage(&local).unwrap();
        assert_eq!(fs::read(new.join("000003.log")).unwrap(), b"new layout");
        assert!(old.join("000003.log").exists());
        fs::remove_dir_all(&local).unwrap();
    }
}
