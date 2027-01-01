use crate::{ActiveStream, IsakosoEngine};
use chrono::Utc;
use isakoso_ai::client::{MAX_OUTPUT_TOKENS, NetworkGuardContext, output_token_limit};
use isakoso_ai::context::{
    ContextAttachmentInput, StagedPromptBundle, build_staged_prompt, format_deduplicated_logs,
    parse_and_verify_analysis,
};
use isakoso_ai::credentials::{
    ApiKeySecret, delete_secret_async, load_secret_async, store_secret_async,
};
use isakoso_ai::{
    classify_url_static, enforce_scheme_policy, is_production_context_name, normalize_base_url,
};
use isakoso_domain::{
    ActivityEntry, AiAnswerEnd, AiAttachmentSpec, AiConnectionTestResult, AiContextEgressPolicy,
    AiContextPolicyEntry, AiModelsResult, AiProviderProfile, AiProviderProfileInput, AiSettings,
    AiStreamEnvelope, AiStreamPayload, ContextId, ErrorDetail, PrepareAiPromptRequest,
    PreparedPromptManifest, ResourceRef,
};
use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

pub(crate) const MANIFEST_TTL: Duration = Duration::from_secs(300);
const COALESCE_INTERVAL: Duration = Duration::from_millis(40);
const COALESCE_BYTES: usize = 256;

pub(crate) struct StagedManifestRecord {
    pub bundle: StagedPromptBundle,
    pub base_url: String,
    pub created_at: Instant,
}

impl IsakosoEngine {
    pub fn get_ai_settings(&self) -> AiSettings {
        self.storage.load_ai_settings().unwrap_or_default()
    }

    pub fn save_ai_settings(&self, mut settings: AiSettings) -> Result<AiSettings, String> {
        settings.max_context_tokens = settings.max_context_tokens.clamp(1024, 32768);
        settings.default_log_tail_lines = settings.default_log_tail_lines.clamp(20, 400);
        settings.default_max_events = settings.default_max_events.clamp(5, 100);
        settings.extra_redacted_prefixes = settings
            .extra_redacted_prefixes
            .into_iter()
            .map(|p| p.trim().to_string())
            .filter(|p| p.len() >= 3)
            .collect();
        self.storage
            .save_ai_settings(&settings)
            .map_err(|e| e.to_string())?;
        Ok(settings)
    }

    pub fn list_ai_profiles(&self) -> Vec<AiProviderProfile> {
        self.storage.list_ai_profiles().unwrap_or_default()
    }

    pub async fn save_ai_profile(
        &self,
        input: AiProviderProfileInput,
    ) -> Result<AiProviderProfile, ErrorDetail> {
        let name = input.name.trim().to_string();
        if name.is_empty() {
            return Err(ErrorDetail::new(
                "AI_INVALID_CONFIG",
                "Profile name cannot be empty.",
                Some(422),
                false,
                None,
            ));
        }
        let model = input.model.trim().to_string();
        if model.is_empty() {
            return Err(ErrorDetail::new(
                "AI_INVALID_CONFIG",
                "Model ID cannot be empty.",
                Some(422),
                false,
                None,
            ));
        }

        let normalized_url =
            normalize_base_url(&input.base_url).map_err(|e| e.to_error_detail())?;
        let endpoint_class =
            classify_url_static(&normalized_url).map_err(|e| e.to_error_detail())?;
        enforce_scheme_policy(&normalized_url, endpoint_class, input.allow_insecure_lan_http)
            .map_err(|e| e.to_error_detail())?;

        let now = Utc::now();
        let mut existing = match input.id.as_deref() {
            Some(id) => self
                .storage
                .get_ai_profile(id)
                .map_err(|e| ErrorDetail::new("STORAGE_ERROR", e.to_string(), None, false, None))?,
            None => None,
        };
        // A key belongs to the server it was entered for. Remove it before the address changes,
        // even if none is recorded: storing one may have worked and recording it failed.
        if let Some(old) = &existing
            && url::Url::parse(&old.base_url).map(|u| u.origin()) != Ok(normalized_url.origin())
        {
            existing = Some(self.clear_ai_profile_secret(&old.id).await?);
        }
        let id = existing
            .as_ref()
            .map(|p| p.id.clone())
            .or_else(|| input.id.filter(|s| !s.trim().is_empty()))
            .unwrap_or_else(|| Uuid::new_v4().to_string());

        let existing_profiles = self.list_ai_profiles();
        let is_default = input.is_default || existing_profiles.is_empty();

        let profile = AiProviderProfile {
            id: id.clone(),
            name,
            preset: input.preset,
            base_url: normalized_url.to_string(),
            endpoint_class,
            model,
            auth_mode: input.auth_mode,
            proxy_mode: input.proxy_mode,
            structured_output_mode: input.structured_output_mode,
            ca_cert_path: input
                .ca_cert_path
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
            allow_insecure_lan_http: input.allow_insecure_lan_http,
            first_byte_timeout_secs: input.first_byte_timeout_secs.clamp(5, 180),
            max_output_tokens: input.max_output_tokens.clamp(128, MAX_OUTPUT_TOKENS),
            temperature: input.temperature.clamp(0.0, 1.5),
            is_default,
            has_api_key: existing.as_ref().is_some_and(|e| e.has_api_key),
            key_last4: existing.as_ref().and_then(|e| e.key_last4.clone()),
            key_updated_at: existing.as_ref().and_then(|e| e.key_updated_at),
            created_at: existing.as_ref().map(|e| e.created_at).unwrap_or(now),
            updated_at: now,
        };

        self.storage.upsert_ai_profile(&profile).map_err(|e| {
            ErrorDetail::new("STORAGE_ERROR", e.to_string(), None, false, None)
        })?;
        self.ai_provider.clear_profile_capabilities(&profile.id);

        if profile.is_default {
            let mut settings = self.get_ai_settings();
            settings.default_profile_id = Some(profile.id.clone());
            let _ = self.storage.save_ai_settings(&settings);
        }

        self.diagnostics.record(
            "INFO",
            "ai",
            &format!(
                "Saved AI profile '{}' ({:?}, model '{}').",
                profile.name, profile.endpoint_class, profile.model
            ),
        );
        Ok(profile)
    }

    pub async fn delete_ai_profile(&self, profile_id: &str) -> Result<(), ErrorDetail> {
        let _ = delete_secret_async(Arc::clone(&self.ai_secrets), profile_id.to_string()).await;
        self.storage
            .delete_ai_profile(profile_id)
            .map_err(|e| ErrorDetail::new("STORAGE_ERROR", e.to_string(), None, false, None))?;
        self.ai_provider.clear_profile_capabilities(profile_id);

        let mut settings = self.get_ai_settings();
        if settings.default_profile_id.as_deref() == Some(profile_id) {
            let remaining = self.list_ai_profiles();
            settings.default_profile_id = remaining.first().map(|p| p.id.clone());
            if remaining.is_empty() {
                settings.enabled = false;
            }
            let _ = self.storage.save_ai_settings(&settings);
        }
        Ok(())
    }

    pub async fn set_ai_profile_secret(
        &self,
        profile_id: &str,
        api_key: String,
    ) -> Result<AiProviderProfile, ErrorDetail> {
        let _existing = self
            .storage
            .get_ai_profile(profile_id)
            .map_err(|e| ErrorDetail::new("STORAGE_ERROR", e.to_string(), None, false, None))?
            .ok_or_else(|| {
                ErrorDetail::new("NOT_FOUND", "AI profile not found.", Some(404), false, None)
            })?;

        let secret = ApiKeySecret::new(api_key).map_err(|e| e.to_error_detail())?;
        let last4 = secret.last4();
        store_secret_async(Arc::clone(&self.ai_secrets), profile_id.to_string(), secret)
            .await
            .map_err(|e| e.to_error_detail())?;

        self.storage
            .update_ai_profile_key_metadata(profile_id, true, last4.as_deref(), Some(Utc::now()))
            .map_err(|e| ErrorDetail::new("STORAGE_ERROR", e.to_string(), None, false, None))?;

        self.diagnostics.record(
            "INFO",
            "ai",
            &format!("Stored API key in Windows Credential Manager for profile '{profile_id}'."),
        );

        self.storage
            .get_ai_profile(profile_id)
            .map_err(|e| ErrorDetail::new("STORAGE_ERROR", e.to_string(), None, false, None))?
            .ok_or_else(|| {
                ErrorDetail::new("NOT_FOUND", "AI profile not found.", Some(404), false, None)
            })
    }

    pub async fn clear_ai_profile_secret(
        &self,
        profile_id: &str,
    ) -> Result<AiProviderProfile, ErrorDetail> {
        delete_secret_async(Arc::clone(&self.ai_secrets), profile_id.to_string())
            .await
            .map_err(|e| e.to_error_detail())?;

        self.storage
            .update_ai_profile_key_metadata(profile_id, false, None, None)
            .map_err(|e| ErrorDetail::new("STORAGE_ERROR", e.to_string(), None, false, None))?;

        self.diagnostics.record(
            "INFO",
            "ai",
            &format!("Cleared API key from Windows Credential Manager for profile '{profile_id}'."),
        );

        self.storage
            .get_ai_profile(profile_id)
            .map_err(|e| ErrorDetail::new("STORAGE_ERROR", e.to_string(), None, false, None))?
            .ok_or_else(|| {
                ErrorDetail::new("NOT_FOUND", "AI profile not found.", Some(404), false, None)
            })
    }

    pub fn list_ai_context_policies(&self) -> Vec<AiContextPolicyEntry> {
        self.storage.list_ai_context_policies().unwrap_or_default()
    }

    pub fn set_ai_context_policy(
        &self,
        context_id: ContextId,
        policy: AiContextEgressPolicy,
        scrub_network_and_pii_override: Option<bool>,
    ) -> Result<AiContextPolicyEntry, String> {
        let entry = AiContextPolicyEntry {
            context_id,
            policy,
            scrub_network_and_pii_override,
            updated_at: Utc::now(),
        };
        self.storage
            .set_ai_context_policy(&entry)
            .map_err(|e| e.to_string())?;
        Ok(entry)
    }

    async fn build_network_guard(&self) -> NetworkGuardContext {
        let blocked_loopback_ports = self
            .port_forwards
            .read()
            .await
            .values()
            .map(|pf| pf.info.local_port)
            .collect();

        let mut blocked_k8s_servers = Vec::new();
        for rt in self.contexts.read().await.values() {
            if let Ok(parsed) = url::Url::parse(&rt.info.server)
                && let Some(host) = parsed.host_str()
                && let Some(port) = parsed.port_or_known_default()
            {
                let clean = host.trim_start_matches('[').trim_end_matches(']');
                blocked_k8s_servers.push((clean.to_string(), port));
            }
        }

        NetworkGuardContext {
            blocked_loopback_ports,
            blocked_k8s_servers,
        }
    }

    pub async fn test_ai_connection(
        &self,
        profile_id: &str,
    ) -> Result<AiConnectionTestResult, ErrorDetail> {
        let profile = self
            .storage
            .get_ai_profile(profile_id)
            .map_err(|e| ErrorDetail::new("STORAGE_ERROR", e.to_string(), None, false, None))?
            .ok_or_else(|| {
                ErrorDetail::new("NOT_FOUND", "AI profile not found.", Some(404), false, None)
            })?;
        let secret = load_secret_async(Arc::clone(&self.ai_secrets), profile.id.clone())
            .await
            .map_err(|e| e.to_error_detail())?;
        let guard = self.build_network_guard().await;
        Ok(self
            .ai_provider
            .test_connection(&profile, secret, &guard)
            .await)
    }

    pub async fn list_ai_models(&self, profile_id: &str) -> Result<AiModelsResult, ErrorDetail> {
        let profile = self
            .storage
            .get_ai_profile(profile_id)
            .map_err(|e| ErrorDetail::new("STORAGE_ERROR", e.to_string(), None, false, None))?
            .ok_or_else(|| {
                ErrorDetail::new("NOT_FOUND", "AI profile not found.", Some(404), false, None)
            })?;
        let secret = load_secret_async(Arc::clone(&self.ai_secrets), profile.id.clone())
            .await
            .map_err(|e| e.to_error_detail())?;
        let guard = self.build_network_guard().await;
        Ok(self.ai_provider.list_models(&profile, secret, &guard).await)
    }

    fn effective_context_policy(
        &self,
        context_id: &ContextId,
        settings: &AiSettings,
    ) -> (AiContextEgressPolicy, bool) {
        let policies = self.list_ai_context_policies();
        if let Some(entry) = policies.into_iter().find(|p| &p.context_id == context_id) {
            (
                entry.policy,
                entry
                    .scrub_network_and_pii_override
                    .unwrap_or(settings.scrub_network_and_pii),
            )
        } else {
            (settings.default_context_policy, settings.scrub_network_and_pii)
        }
    }

    fn resolve_active_profile(
        &self,
        requested_profile_id: Option<&str>,
        settings: &AiSettings,
    ) -> Result<AiProviderProfile, ErrorDetail> {
        let profiles = self.list_ai_profiles();
        let selected = requested_profile_id
            .and_then(|id| profiles.iter().find(|p| p.id == id).cloned())
            .or_else(|| {
                settings
                    .default_profile_id
                    .as_deref()
                    .and_then(|id| profiles.iter().find(|p| p.id == id).cloned())
            })
            .or_else(|| profiles.iter().find(|p| p.is_default).cloned())
            .or_else(|| profiles.into_iter().next());

        selected.ok_or_else(|| {
            ErrorDetail::new(
                "AI_UNCONFIGURED",
                "No AI provider profile configured. Configure a profile in Settings -> AI Assistant.",
                Some(422),
                false,
                Some("Open Settings -> AI Assistant to add a local or cloud endpoint.".into()),
            )
        })
    }

    pub async fn prepare_ai_prompt(
        &self,
        req: PrepareAiPromptRequest,
    ) -> Result<PreparedPromptManifest, ErrorDetail> {
        let settings = self.get_ai_settings();
        if !settings.enabled {
            return Err(ErrorDetail::new(
                "AI_DISABLED",
                "AI Assistant is disabled. Enable it in Settings -> AI Assistant to prepare prompts.",
                Some(403),
                false,
                None,
            ));
        }

        // Strict (ContextId, Generation) guard
        let cur_ctx = self.active_context.read().await.clone();
        let cur_gen = self.current_generation().await;
        if cur_ctx.as_ref() != Some(&req.context_id) || cur_gen != req.generation {
            return Err(ErrorDetail::new(
                "STALE_CONTEXT_GENERATION",
                "Active context or namespace scope changed before prompt preparation completed.",
                Some(409),
                true,
                Some("Retry from the current context.".into()),
            ));
        }

        let (egress_policy, default_scrub) =
            self.effective_context_policy(&req.context_id, &settings);
        if egress_policy == AiContextEgressPolicy::Block {
            return Err(ErrorDetail::new(
                "AI_CONTEXT_BLOCKED",
                format!(
                    "AI egress is blocked for context '{}' by your Settings policy.",
                    req.context_id.as_str()
                ),
                Some(403),
                false,
                Some("Change this context's policy in Settings -> AI Assistant if you wish to allow analysis.".into()),
            ));
        }

        let profile = self.resolve_active_profile(req.profile_id.as_deref(), &settings)?;
        let normalized_url =
            normalize_base_url(&profile.base_url).map_err(|e| e.to_error_detail())?;
        let host = normalized_url.host_str().unwrap_or("unknown-host");
        let endpoint_host = match normalized_url.port() {
            Some(port) => format!("{host}:{port}"),
            None => host.to_string(),
        };

        let (context_name, cluster_name) = self
            .contexts
            .read()
            .await
            .get(&req.context_id)
            .map(|r| (r.info.name.clone(), r.info.cluster_name.clone()))
            .unwrap_or_else(|| (req.context_id.as_str().to_string(), String::new()));
        let is_prod = is_production_context_name(&context_name, &cluster_name);
        let scrub_pii = req.scrub_network_and_pii.unwrap_or(default_scrub);

        // Gather & sanitize attachments strictly in Rust
        let mut att_inputs: Vec<ContextAttachmentInput> = Vec::new();
        let mut default_target: Option<ResourceRef> = None;

        for (idx, spec) in req.attachments.into_iter().enumerate() {
            match spec {
                AiAttachmentSpec::ResourceSummary { target } => {
                    if default_target.is_none() {
                        default_target = Some(target.clone());
                    }
                    let detail_res = self.get_detail(&target, req.generation).await;
                    if let Some(detail) = detail_res.data {
                        let mut lines = vec![
                            format!(
                                "Resource: {}/{} (apiVersion: {}, namespace: {})",
                                detail.summary.resource_ref.kind,
                                detail.summary.resource_ref.name,
                                detail.summary.resource_ref.api_version,
                                detail
                                    .summary
                                    .resource_ref
                                    .namespace
                                    .as_deref()
                                    .unwrap_or("<cluster>")
                            ),
                            format!(
                                "Status: {} (health: {:?})",
                                detail.summary.status_label, detail.summary.health
                            ),
                        ];
                        if let Some(owner) = detail.summary.gitops_owner() {
                            lines.push(format!(
                                "GitOps / Controller Owner: {} ({})",
                                owner.tool, owner.indicator
                            ));
                        }
                        if !detail.summary.containers.is_empty() {
                            lines.push("Containers:".into());
                            for c in &detail.summary.containers {
                                lines.push(format!(
                                    "  - {} (init={}): image={}, ready={}, state={}, reason={}, restarts={}, req={}/{}, lim={}/{}",
                                    c.name,
                                    c.is_init,
                                    c.image,
                                    c.ready,
                                    c.state,
                                    c.reason.as_deref().unwrap_or("-"),
                                    c.restarts,
                                    c.cpu_request.as_deref().unwrap_or("-"),
                                    c.memory_request.as_deref().unwrap_or("-"),
                                    c.cpu_limit.as_deref().unwrap_or("-"),
                                    c.memory_limit.as_deref().unwrap_or("-"),
                                ));
                                if let Some(last) = &c.last_termination {
                                    lines.push(format!(
                                        "    previous run ended: reason={}, exitCode={}, at={}",
                                        last.reason.as_deref().unwrap_or("-"),
                                        last.exit_code.map_or("-".into(), |code| code.to_string()),
                                        last.finished_at.as_deref().unwrap_or("-"),
                                    ));
                                }
                            }
                        }
                        if !detail.conditions.is_empty() {
                            lines.push("Conditions:".into());
                            for cond in &detail.conditions {
                                lines.push(format!(
                                    "  - {}: status={} reason={} message={}",
                                    cond.condition_type,
                                    cond.status,
                                    cond.reason.as_deref().unwrap_or("-"),
                                    cond.message.as_deref().unwrap_or("-")
                                ));
                            }
                        }
                        if !detail.metrics_note.is_empty() {
                            lines.push(
                                "Negative Fact: Live CPU and memory usage was not read. Whether the cluster provides it is unknown."
                                    .into(),
                            );
                        }
                        if detail.summary.resource_ref.kind == "Secret" {
                            lines.push(
                                "Negative Fact: Kubernetes Secret values are hard-blocked and omitted."
                                    .into(),
                            );
                            if let Some(keys) = detail.secret_keys {
                                let meta: Vec<String> = keys
                                    .iter()
                                    .map(|k| format!("{} ({} bytes, masked)", k.key, k.byte_length))
                                    .collect();
                                lines.push(format!("Secret key metadata only: {}", meta.join(", ")));
                            }
                        }

                        att_inputs.push(ContextAttachmentInput {
                            id: format!("summary-{idx}"),
                            label: format!(
                                "{} {} summary",
                                detail.summary.resource_ref.kind, detail.summary.resource_ref.name
                            ),
                            kind: "summary".into(),
                            priority: 0,
                            raw_text: lines.join("\n"),
                            raw_json: None,
                            log_seqs: Vec::new(),
                            event_reasons: Vec::new(),
                            resource_refs: vec![(
                                detail.summary.resource_ref.kind.clone(),
                                detail.summary.resource_ref.name.clone(),
                                detail.summary.resource_ref.namespace.clone(),
                            )],
                        });
                    }
                }
                AiAttachmentSpec::ResourceYaml { target } => {
                    if default_target.is_none() {
                        default_target = Some(target.clone());
                    }
                    let detail_res = self.get_detail(&target, req.generation).await;
                    if let Some(detail) = detail_res.data {
                        // HARD SECURITY INVARIANT: Never attach Secret data/stringData YAML
                        if detail.summary.resource_ref.kind.eq_ignore_ascii_case("Secret") {
                            let meta: Vec<String> = detail
                                .secret_keys
                                .unwrap_or_default()
                                .iter()
                                .map(|k| format!("  - {}: <MASKED {} bytes>", k.key, k.byte_length))
                                .collect();
                            att_inputs.push(ContextAttachmentInput {
                                id: format!("yaml-{idx}"),
                                label: format!(
                                    "Secret {} metadata only (values blocked)",
                                    target.name
                                ),
                                kind: "yaml".into(),
                                priority: 3,
                                raw_text: format!(
                                    "apiVersion: v1\nkind: Secret\nmetadata:\n  name: {}\n  namespace: {}\n# Secret data/stringData values are hard-blocked from AI egress\nmaskedKeys:\n{}",
                                    target.name,
                                    target.namespace.as_deref().unwrap_or("default"),
                                    meta.join("\n")
                                ),
                                raw_json: None,
                                log_seqs: Vec::new(),
                                event_reasons: Vec::new(),
                                resource_refs: vec![(
                                    "Secret".into(),
                                    target.name.clone(),
                                    target.namespace.clone(),
                                )],
                            });
                        } else {
                            let parsed_json =
                                serde_yaml_ng::from_str::<serde_json::Value>(&detail.yaml).ok();
                            att_inputs.push(ContextAttachmentInput {
                                id: format!("yaml-{idx}"),
                                label: format!("{} {} YAML", target.kind, target.name),
                                kind: "yaml".into(),
                                priority: 3,
                                raw_text: detail.yaml,
                                raw_json: parsed_json,
                                log_seqs: Vec::new(),
                                event_reasons: Vec::new(),
                                resource_refs: vec![(
                                    target.kind.clone(),
                                    target.name.clone(),
                                    target.namespace.clone(),
                                )],
                            });
                        }
                    }
                }
                AiAttachmentSpec::ResourceEvents { target, max_events } => {
                    if default_target.is_none() {
                        default_target = Some(target.clone());
                    }
                    let detail_res = self.get_detail(&target, req.generation).await;
                    if let Some(detail) = detail_res.data {
                        let cap = max_events
                            .unwrap_or(settings.default_max_events)
                            .clamp(1, 100) as usize;
                        let mut reasons = Vec::new();
                        let mut lines = Vec::new();
                        for ev in detail.events.into_iter().take(cap) {
                            reasons.push(ev.reason.clone());
                            lines.push(format!(
                                "[Event: {}] ({} x{}) {} - {}",
                                ev.reason,
                                ev.event_type,
                                ev.count,
                                ev.last_seen.as_deref().unwrap_or("-"),
                                ev.message
                            ));
                        }
                        if let Some(error) = &detail.events_error {
                            lines.push(format!(
                                "Events for this resource could not be read ({}), so it is unknown whether there are any.",
                                error.code
                            ));
                        } else if lines.is_empty() {
                            lines.push("No recent Kubernetes Events recorded for this resource.".into());
                        }
                        let count = match detail.events_error {
                            Some(_) => "not read".to_string(),
                            None => reasons.len().to_string(),
                        };
                        att_inputs.push(ContextAttachmentInput {
                            id: format!("events-{idx}"),
                            label: format!("{} {} events ({count})", target.kind, target.name),
                            kind: "events".into(),
                            priority: 1,
                            raw_text: lines.join("\n"),
                            raw_json: None,
                            log_seqs: Vec::new(),
                            event_reasons: reasons,
                            resource_refs: vec![(
                                target.kind.clone(),
                                target.name.clone(),
                                target.namespace.clone(),
                            )],
                        });
                    }
                }
                AiAttachmentSpec::PodLogs {
                    namespace,
                    pod_name,
                    container,
                    previous,
                    lines,
                } => {
                    let tail_cap = settings.default_log_tail_lines.clamp(10, 400) as usize;
                    let pairs: Vec<(u64, &str)> =
                        lines.iter().map(|l| (l.seq, l.text.as_str())).collect();
                    let (formatted, seqs) = format_deduplicated_logs(&pairs, tail_cap);
                    let header = format!(
                        "Pod logs: {namespace}/{pod_name} (container={}, previous={})\n\
                         These are the last {} of the {} lines loaded in the app, after its filters. The full log may hold more.\n",
                        container.as_deref().unwrap_or("default"),
                        previous,
                        pairs.len().min(tail_cap),
                        pairs.len(),
                    );
                    att_inputs.push(ContextAttachmentInput {
                        id: format!("logs-{idx}"),
                        label: format!(
                            "Pod {pod_name} {}logs ({} lines)",
                            if previous { "previous " } else { "" },
                            seqs.len()
                        ),
                        kind: "logs".into(),
                        priority: 2,
                        raw_text: format!("{header}{formatted}"),
                        raw_json: None,
                        log_seqs: seqs,
                        event_reasons: Vec::new(),
                        resource_refs: vec![("Pod".into(), pod_name, Some(namespace))],
                    });
                }
                AiAttachmentSpec::Incidents { findings } => {
                    let mut lines = Vec::new();
                    let mut refs = Vec::new();
                    let mut reasons = Vec::new();
                    for f in findings.into_iter().take(25) {
                        refs.push((
                            f.target.kind.clone(),
                            f.target.name.clone(),
                            f.target.namespace.clone(),
                        ));
                        lines.push(format!(
                            "- [{:?}] [{}/{}] {} (x{}): {}",
                            f.severity,
                            f.target.kind,
                            f.target.name,
                            f.title,
                            f.occurrence_count,
                            f.summary
                        ));
                        for ev in f.evidence.into_iter().take(4) {
                            if ev.source.eq_ignore_ascii_case("Event") {
                                reasons.push(ev.field.clone());
                            }
                            lines.push(format!("    evidence({}.{}): {}", ev.source, ev.field, ev.message));
                        }
                    }
                    att_inputs.push(ContextAttachmentInput {
                        id: format!("incidents-{idx}"),
                        label: format!("Active incidents ({})", refs.len()),
                        kind: "incidents".into(),
                        priority: 1,
                        raw_text: lines.join("\n"),
                        raw_json: None,
                        log_seqs: Vec::new(),
                        event_reasons: reasons,
                        resource_refs: refs,
                    });
                }
                AiAttachmentSpec::RbacDenial {
                    verb,
                    group,
                    resource,
                    subresource,
                    namespace,
                    name,
                    reason,
                } => {
                    let body = format!(
                        "RBAC Access Denial (SelfSubjectAccessReview / 403):\n\
                         - verb: {verb}\n\
                         - apiGroup: {}\n\
                         - resource: {resource}\n\
                         - subresource: {}\n\
                         - namespace: {}\n\
                         - resourceName: {}\n\
                         - apiServerReason: {reason}",
                        if group.is_empty() { "\"\" (core)" } else { &group },
                        subresource.as_deref().unwrap_or("<none>"),
                        namespace.as_deref().unwrap_or("<cluster-scoped>"),
                        name.as_deref().unwrap_or("<any>"),
                    );
                    att_inputs.push(ContextAttachmentInput {
                        id: format!("rbac-{idx}"),
                        label: format!("RBAC denial: {verb} {resource}"),
                        kind: "rbac".into(),
                        priority: 1,
                        raw_text: body,
                        raw_json: None,
                        log_seqs: Vec::new(),
                        event_reasons: Vec::new(),
                        resource_refs: Vec::new(),
                    });
                }
                AiAttachmentSpec::TopologyNeighborhood {
                    focus,
                    upstream,
                    downstream,
                    neighbor_summaries,
                } => {
                    if default_target.is_none() {
                        default_target = Some(focus.clone());
                    }
                    let mut lines = vec![format!(
                        "Focus node: {}/{} (namespace: {})",
                        focus.kind,
                        focus.name,
                        focus.namespace.as_deref().unwrap_or("<cluster>")
                    )];
                    let mut refs = vec![(
                        focus.kind.clone(),
                        focus.name.clone(),
                        focus.namespace.clone(),
                    )];
                    lines.push(format!("Upstream / Dependent edges ({}):", upstream.len()));
                    for e in upstream.iter().take(40) {
                        lines.push(format!(
                            "  - [{:?}] {} -> {} (via {} = {})",
                            e.edge_kind,
                            e.source_label,
                            e.target_label,
                            e.provenance_field,
                            e.provenance_detail
                        ));
                    }
                    lines.push(format!("Downstream / Outgoing edges ({}):", downstream.len()));
                    for e in downstream.iter().take(40) {
                        lines.push(format!(
                            "  - [{:?}] {} -> {} (via {} = {})",
                            e.edge_kind,
                            e.source_label,
                            e.target_label,
                            e.provenance_field,
                            e.provenance_detail
                        ));
                    }
                    if !neighbor_summaries.is_empty() {
                        lines.push("Neighbor states:".into());
                        for ns in neighbor_summaries.iter().take(30) {
                            lines.push(format!("  - {ns}"));
                        }
                    }
                    refs.extend(
                        upstream
                            .into_iter()
                            .map(|e| parse_graph_node_ref(&e.source_kind, &e.source_label)),
                    );
                    refs.extend(
                        downstream
                            .into_iter()
                            .map(|e| parse_graph_node_ref(&e.target_kind, &e.target_label)),
                    );
                    att_inputs.push(ContextAttachmentInput {
                        id: format!("topology-{idx}"),
                        label: format!("Dependency blast radius for {}/{}", focus.kind, focus.name),
                        kind: "topology".into(),
                        priority: 4,
                        raw_text: lines.join("\n"),
                        raw_json: None,
                        log_seqs: Vec::new(),
                        event_reasons: Vec::new(),
                        resource_refs: refs,
                    });
                }
                AiAttachmentSpec::HelmDiff {
                    namespace,
                    release_name,
                    from_revision,
                    to_revision,
                    diff,
                } => {
                    let mut lines = vec![
                        format!(
                            "Helm release '{release_name}' in namespace '{namespace}': rev {from_revision} -> rev {to_revision}"
                        ),
                        format!(
                            "Chart version: {} -> {} | App version: {} -> {}",
                            diff.from_chart_version,
                            diff.to_chart_version,
                            diff.from_app_version,
                            diff.to_app_version
                        ),
                        format!(
                            "Secret manifests redacted from diff: {}",
                            diff.secrets_redacted_count
                        ),
                        format!("Values changes ({}):", diff.values_diff.len()),
                    ];
                    for v in diff.values_diff.iter().take(60) {
                        lines.push(format!("  {}", v.display));
                    }
                    lines.push(format!("Rendered resource changes ({}):", diff.resource_diffs.len()));
                    let mut refs = Vec::new();
                    for r in diff.resource_diffs.iter().take(25) {
                        refs.push((r.kind.clone(), r.name.clone(), r.namespace.clone()));
                        lines.push(format!("  * [{}] {}/{}", r.change_type, r.kind, r.name));
                        for l in r.diff_lines.iter().take(20) {
                            lines.push(format!("      {}", l.display));
                        }
                    }
                    att_inputs.push(ContextAttachmentInput {
                        id: format!("helmdiff-{idx}"),
                        label: format!(
                            "Helm diff {release_name} r{from_revision}->r{to_revision}"
                        ),
                        kind: "helmDiff".into(),
                        priority: 1,
                        raw_text: lines.join("\n"),
                        raw_json: None,
                        log_seqs: Vec::new(),
                        event_reasons: Vec::new(),
                        resource_refs: refs,
                    });
                }
            }
        }

        let disabled_set: HashSet<String> = req.disabled_attachment_ids.into_iter().collect();
        let bundle = build_staged_prompt(
            req.context_id,
            context_name,
            req.generation,
            req.task_kind,
            &profile,
            endpoint_host,
            egress_policy,
            is_prod,
            &settings,
            scrub_pii,
            &req.user_prompt,
            att_inputs,
            &disabled_set,
            default_target,
        );

        let manifest = bundle.manifest.clone();
        let now = Instant::now();
        let mut guard = self.staged_manifests.write().await;
        guard.retain(|_, v| now.duration_since(v.created_at) < MANIFEST_TTL);
        guard.insert(
            manifest.manifest_id.clone(),
            StagedManifestRecord {
                bundle,
                base_url: profile.base_url,
                created_at: now,
            },
        );
        Ok(manifest)
    }

    pub async fn send_ai_prompt<F>(
        &self,
        manifest_id: &str,
        emit: F,
    ) -> Result<String, ErrorDetail>
    where
        F: Fn(AiStreamEnvelope) + Send + Sync + 'static,
    {
        let settings = self.get_ai_settings();
        if !settings.enabled {
            return Err(ErrorDetail::new(
                "AI_DISABLED",
                "AI Assistant is disabled.",
                Some(403),
                false,
                None,
            ));
        }

        let staged = self
            .staged_manifests
            .write()
            .await
            .remove(manifest_id)
            .ok_or_else(|| {
                ErrorDetail::new(
                    "MANIFEST_EXPIRED",
                    "Prepared prompt manifest expired or was cleared by a context switch. Prepare again before sending.",
                    Some(409),
                    true,
                    None,
                )
            })?;

        if staged.created_at.elapsed() >= MANIFEST_TTL {
            return Err(ErrorDetail::new(
                "MANIFEST_EXPIRED",
                "Prepared prompt manifest expired (5-minute TTL). Prepare again before sending.",
                Some(409),
                true,
                None,
            ));
        }

        let bundle = staged.bundle;
        let manifest = bundle.manifest.clone();

        // Re-verify (ContextId, Generation) and egress policy strictly before egress
        let cur_ctx = self.active_context.read().await.clone();
        let cur_gen = self.current_generation().await;
        if cur_ctx.as_ref() != Some(&manifest.context_id) || cur_gen != manifest.generation {
            return Err(ErrorDetail::new(
                "STALE_CONTEXT_GENERATION",
                "Active context or namespace scope changed; aborted AI send.",
                Some(409),
                true,
                None,
            ));
        }
        let (policy, _) = self.effective_context_policy(&manifest.context_id, &settings);
        if policy == AiContextEgressPolicy::Block {
            return Err(ErrorDetail::new(
                "AI_CONTEXT_BLOCKED",
                "AI egress is blocked for this context.",
                Some(403),
                false,
                None,
            ));
        }

        let profile = self
            .storage
            .get_ai_profile(&manifest.profile_id)
            .map_err(|e| ErrorDetail::new("STORAGE_ERROR", e.to_string(), None, false, None))?
            .ok_or_else(|| {
                ErrorDetail::new("NOT_FOUND", "Configured AI profile no longer exists.", Some(404), false, None)
            })?;
        if profile.base_url != staged.base_url {
            return Err(ErrorDetail::new(
                "AI_ENDPOINT_CHANGED",
                "The AI profile now uses a different address from the one you reviewed, so nothing was sent.",
                Some(409),
                true,
                Some("Prepare the prompt again and check where it goes.".into()),
            ));
        }
        let secret = load_secret_async(Arc::clone(&self.ai_secrets), profile.id.clone())
            .await
            .map_err(|e| e.to_error_detail())?;
        let net_guard = self.build_network_guard().await;

        let stream_id = Uuid::new_v4().to_string();
        let cancel = CancellationToken::new();
        self.ai_streams.write().await.insert(
            stream_id.clone(),
            ActiveStream {
                cancel: cancel.clone(),
                context_id: manifest.context_id.clone(),
            },
        );

        let provider = Arc::clone(&self.ai_provider);
        let storage = Arc::clone(&self.storage);
        let diagnostics = Arc::clone(&self.diagnostics);
        let ai_streams_ref = Arc::clone(&self.ai_streams);
        let sid = stream_id.clone();

        tokio::spawn(async move {
            let emit = Arc::new(emit);
            let mut seq = 1u64;
            emit(AiStreamEnvelope {
                stream_id: sid.clone(),
                manifest_id: manifest.manifest_id.clone(),
                context_id: manifest.context_id.clone(),
                generation: manifest.generation,
                seq,
                payload: AiStreamPayload::Started {
                    model: profile.model.clone(),
                    endpoint_host: manifest.endpoint_host.clone(),
                    endpoint_class: profile.endpoint_class,
                },
            });
            seq += 1;

            // Coalesce deltas at 40ms / 256 bytes over an unbounded in-task channel
            let (tx, mut rx) = mpsc::unbounded_channel::<(Option<String>, Option<String>)>();
            let emit_coalesce = Arc::clone(&emit);
            let sid_c = sid.clone();
            let mid_c = manifest.manifest_id.clone();
            let cid_c = manifest.context_id.clone();
            let gen_c = manifest.generation;

            let forwarder = tokio::spawn(async move {
                let mut cur_seq = seq;
                let mut pending_text = String::new();
                let mut pending_reason = String::new();
                let mut partial_all = String::new();
                let mut ticker = tokio::time::interval(COALESCE_INTERVAL);
                ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

                loop {
                    tokio::select! {
                        maybe = rx.recv() => {
                            match maybe {
                                Some((t, r)) => {
                                    if let Some(txt) = t {
                                        partial_all.push_str(&txt);
                                        pending_text.push_str(&txt);
                                    }
                                    if let Some(rsn) = r {
                                        pending_reason.push_str(&rsn);
                                    }
                                    if pending_text.len() + pending_reason.len() >= COALESCE_BYTES {
                                        let text = std::mem::take(&mut pending_text);
                                        let reasoning = (!pending_reason.is_empty()).then(|| std::mem::take(&mut pending_reason));
                                        emit_coalesce(AiStreamEnvelope {
                                            stream_id: sid_c.clone(),
                                            manifest_id: mid_c.clone(),
                                            context_id: cid_c.clone(),
                                            generation: gen_c,
                                            seq: cur_seq,
                                            payload: AiStreamPayload::Delta { text, reasoning },
                                        });
                                        cur_seq += 1;
                                    }
                                }
                                None => {
                                    if !pending_text.is_empty() || !pending_reason.is_empty() {
                                        let text = std::mem::take(&mut pending_text);
                                        let reasoning = (!pending_reason.is_empty()).then(|| std::mem::take(&mut pending_reason));
                                        emit_coalesce(AiStreamEnvelope {
                                            stream_id: sid_c.clone(),
                                            manifest_id: mid_c.clone(),
                                            context_id: cid_c.clone(),
                                            generation: gen_c,
                                            seq: cur_seq,
                                            payload: AiStreamPayload::Delta { text, reasoning },
                                        });
                                        cur_seq += 1;
                                    }
                                    break;
                                }
                            }
                        }
                        _ = ticker.tick() => {
                            if !pending_text.is_empty() || !pending_reason.is_empty() {
                                let text = std::mem::take(&mut pending_text);
                                let reasoning = (!pending_reason.is_empty()).then(|| std::mem::take(&mut pending_reason));
                                emit_coalesce(AiStreamEnvelope {
                                    stream_id: sid_c.clone(),
                                    manifest_id: mid_c.clone(),
                                    context_id: cid_c.clone(),
                                    generation: gen_c,
                                    seq: cur_seq,
                                    payload: AiStreamPayload::Delta { text, reasoning },
                                });
                                cur_seq += 1;
                            }
                        }
                    }
                }
                (cur_seq, partial_all)
            });

            let stream_res = provider
                .stream_chat_completion(
                    &profile,
                    secret,
                    &bundle.system_prompt,
                    &bundle.user_message,
                    cancel.clone(),
                    &net_guard,
                    |chunk| {
                        let _ = tx.send((chunk.text, chunk.reasoning));
                    },
                )
                .await;

            drop(tx);
            let (final_seq, partial_text) = forwarder.await.unwrap_or((seq, String::new()));

            let included_atts = manifest.attachments.iter().filter(|a| a.included).count();
            let redactions = manifest.redaction_stats.total();
            let corr_id = Uuid::new_v4().to_string();

            match stream_res {
                Ok(outcome) => {
                    let structured = parse_and_verify_analysis(
                        &outcome.full_text,
                        &outcome.structured_mode_used,
                        &bundle.citation_index,
                        bundle.default_target.as_ref(),
                        &manifest.context_id,
                    );
                    let incomplete = match outcome.end {
                        AiAnswerEnd::Finished => None,
                        AiAnswerEnd::TokenLimit => Some(format!(
                            "The answer stopped at a token limit (the output limit is {}).",
                            output_token_limit(&profile)
                        )),
                        AiAnswerEnd::ContentFilter => {
                            Some("The AI provider's content filter stopped the answer.".to_string())
                        }
                        AiAnswerEnd::Interrupted => {
                            Some("The AI server stopped before the answer was done.".to_string())
                        }
                    };
                    let tok_summary = outcome
                        .usage
                        .as_ref()
                        .and_then(|u| u.total_tokens)
                        .map(|t| format!(", {t} tokens"))
                        .unwrap_or_default();
                    let summary_line = format!(
                        "{} via '{}' ({}, {:?}) - {} attachments, {} bytes, {} redactions{}",
                        manifest.task_kind.label(),
                        profile.name,
                        profile.model,
                        profile.endpoint_class,
                        included_atts,
                        manifest.total_bytes,
                        redactions,
                        tok_summary
                    );
                    let _ = storage.record_activity(&ActivityEntry {
                        id: Uuid::new_v4().to_string(),
                        timestamp: Utc::now(),
                        context_id: manifest.context_id.as_str().to_string(),
                        namespace: bundle
                            .default_target
                            .as_ref()
                            .and_then(|t| t.namespace.clone()),
                        kind: "AiAssistant".into(),
                        name: manifest.endpoint_host.clone(),
                        action: manifest.task_kind.label().into(),
                        summary: summary_line,
                        outcome: if incomplete.is_some() {
                            "partial"
                        } else {
                            "succeeded"
                        }
                        .into(),
                        error_message: incomplete,
                        correlation_id: corr_id,
                    });
                    emit(AiStreamEnvelope {
                        stream_id: sid.clone(),
                        manifest_id: manifest.manifest_id.clone(),
                        context_id: manifest.context_id.clone(),
                        generation: manifest.generation,
                        seq: final_seq,
                        payload: AiStreamPayload::Completed {
                            result: structured,
                            usage: outcome.usage,
                            duration_ms: outcome.duration_ms,
                            end: outcome.end,
                        },
                    });
                }
                Err(isakoso_ai::AiError::Cancelled) => {
                    let _ = storage.record_activity(&ActivityEntry {
                        id: Uuid::new_v4().to_string(),
                        timestamp: Utc::now(),
                        context_id: manifest.context_id.as_str().to_string(),
                        namespace: bundle
                            .default_target
                            .as_ref()
                            .and_then(|t| t.namespace.clone()),
                        kind: "AiAssistant".into(),
                        name: manifest.endpoint_host.clone(),
                        action: manifest.task_kind.label().into(),
                        summary: format!(
                            "{} via '{}' ({}) cancelled - {} attachments, {} bytes, {} redactions",
                            manifest.task_kind.label(),
                            profile.name,
                            profile.model,
                            included_atts,
                            manifest.total_bytes,
                            redactions
                        ),
                        outcome: "cancelled".into(),
                        error_message: None,
                        correlation_id: corr_id,
                    });
                    emit(AiStreamEnvelope {
                        stream_id: sid.clone(),
                        manifest_id: manifest.manifest_id.clone(),
                        context_id: manifest.context_id.clone(),
                        generation: manifest.generation,
                        seq: final_seq,
                        payload: AiStreamPayload::Cancelled {
                            partial_text,
                            reason: "Stopped by operator or scope change.".into(),
                        },
                    });
                }
                Err(err) => {
                    let state = err.to_request_state();
                    let detail = err.to_error_detail();
                    diagnostics.record(
                        "WARN",
                        "ai",
                        &format!(
                            "AI stream failed ({:?}) on host '{}': {}",
                            state, manifest.endpoint_host, detail.message
                        ),
                    );
                    let _ = storage.record_activity(&ActivityEntry {
                        id: Uuid::new_v4().to_string(),
                        timestamp: Utc::now(),
                        context_id: manifest.context_id.as_str().to_string(),
                        namespace: bundle
                            .default_target
                            .as_ref()
                            .and_then(|t| t.namespace.clone()),
                        kind: "AiAssistant".into(),
                        name: manifest.endpoint_host.clone(),
                        action: manifest.task_kind.label().into(),
                        summary: format!(
                            "{} via '{}' ({}) failed - {} attachments, {} bytes, {} redactions",
                            manifest.task_kind.label(),
                            profile.name,
                            profile.model,
                            included_atts,
                            manifest.total_bytes,
                            redactions
                        ),
                        outcome: "failed".into(),
                        error_message: Some(detail.message.clone()),
                        correlation_id: corr_id,
                    });
                    emit(AiStreamEnvelope {
                        stream_id: sid.clone(),
                        manifest_id: manifest.manifest_id.clone(),
                        context_id: manifest.context_id.clone(),
                        generation: manifest.generation,
                        seq: final_seq,
                        payload: AiStreamPayload::Error {
                            state,
                            error: detail,
                            partial_text,
                        },
                    });
                }
            }

            ai_streams_ref.write().await.remove(&sid);
        });

        Ok(stream_id)
    }

    pub async fn cancel_ai_analysis(&self, stream_id: &str) {
        if let Some(s) = self.ai_streams.write().await.remove(stream_id) {
            s.cancel.cancel();
        }
    }

    pub(crate) async fn cancel_ai_for_context(&self, context_id: &ContextId) {
        {
            let mut streams = self.ai_streams.write().await;
            let ids: Vec<String> = streams
                .iter()
                .filter(|(_, s)| &s.context_id == context_id)
                .map(|(id, _)| id.clone())
                .collect();
            for id in ids {
                if let Some(s) = streams.remove(&id) {
                    s.cancel.cancel();
                }
            }
        }
        self.staged_manifests
            .write()
            .await
            .retain(|_, m| &m.bundle.manifest.context_id != context_id);
    }

    pub(crate) async fn cancel_all_ai(&self) {
        for (_, s) in self.ai_streams.write().await.drain() {
            s.cancel.cancel();
        }
        self.staged_manifests.write().await.clear();
    }
}

fn parse_graph_node_ref(fallback_kind: &str, label: &str) -> (String, String, Option<String>) {
    let parts: Vec<&str> = label.split('/').collect();
    match parts.as_slice() {
        [k, ns, name] if !k.is_empty() && !name.is_empty() => {
            ((*k).to_string(), (*name).to_string(), Some((*ns).to_string()))
        }
        [k, name] if !k.is_empty() && !name.is_empty() => ((*k).to_string(), (*name).to_string(), None),
        _ => (fallback_kind.to_string(), label.to_string(), None),
    }
}
