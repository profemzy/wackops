use crate::ai_gpu::GpuEvidence;
use crate::{ActiveStream, WackOpsEngine};
use chrono::Utc;
use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use wackops_ai::client::{MAX_OUTPUT_TOKENS, NetworkGuardContext, output_token_limit};
use wackops_ai::context::{
    ContextAttachmentInput, MAX_CONTEXT_TOKENS, MIN_CONTEXT_TOKENS, StagedPromptBundle,
    build_staged_prompt, conversation_text, format_deduplicated_logs, parse_and_verify_analysis,
    refer_to_answer,
};
use wackops_ai::credentials::{
    ApiKeySecret, delete_secret_async, load_secret_async, store_secret_async,
};
use wackops_ai::{
    classify_url_static, enforce_scheme_policy, is_production_context_name, normalize_base_url,
};
use wackops_domain::{
    ActivityEntry, AiAnswerEnd, AiAttachmentSpec, AiAuthMode, AiConnectionTestResult,
    AiContextEgressPolicy, AiContextPolicyEntry, AiModelsResult, AiProviderProfile,
    AiProviderProfileInput, AiRequestDetails, AiSettings, AiStreamEnvelope, AiStreamPayload,
    ContextId, ErrorDetail, FindingCategory, HomeOverview, IncidentFinding, NamespaceScope,
    PrepareAiPromptRequest, PreparedPromptManifest, RequestState, ResourceRef,
};

pub(crate) const MANIFEST_TTL: Duration = Duration::from_secs(300);
const COALESCE_INTERVAL: Duration = Duration::from_millis(40);
const COALESCE_BYTES: usize = 256;

pub(crate) struct StagedManifestRecord {
    pub bundle: StagedPromptBundle,
    pub base_url: String,
    pub created_at: Instant,
}

impl WackOpsEngine {
    pub fn get_ai_settings(&self) -> AiSettings {
        self.storage.load_ai_settings().unwrap_or_default()
    }

    pub fn save_ai_settings(&self, mut settings: AiSettings) -> Result<AiSettings, String> {
        settings.max_context_tokens = settings
            .max_context_tokens
            .clamp(MIN_CONTEXT_TOKENS, MAX_CONTEXT_TOKENS);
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
        let given_id = input.id.filter(|s| !s.trim().is_empty());
        // A key belongs to the server it was entered for. Remove it before the address changes,
        // even if none is recorded: storing one may have worked and recording it failed.
        if let Some(old) = &existing {
            if url::Url::parse(&old.base_url).map(|u| u.origin()) != Ok(normalized_url.origin()) {
                existing = Some(self.clear_ai_profile_secret(&old.id).await?);
            }
        } else if let Some(id) = &given_id {
            // The ID of a deleted profile, whose key may still be there
            self.delete_ai_key(id, false).await?;
        }
        let id = existing
            .as_ref()
            .map(|p| p.id.clone())
            .or(given_id)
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

    fn ai_key_is_recorded(&self, profile_id: &str) -> Result<bool, ErrorDetail> {
        self.storage
            .get_ai_profile(profile_id)
            .map(|profile| profile.is_some_and(|p| p.has_api_key))
            .map_err(|e| ErrorDetail::new("STORAGE_ERROR", e.to_string(), None, false, None))
    }

    /// An unrecorded key is never used. Failing to remove one must not block profiles without a key
    /// on a computer that has no usable key store.
    async fn delete_ai_key(&self, profile_id: &str, recorded: bool) -> Result<(), ErrorDetail> {
        match delete_secret_async(Arc::clone(&self.ai_secrets), profile_id.to_string()).await {
            Err(err) if recorded => Err(err.to_error_detail()),
            Err(err) => {
                self.diagnostics.record(
                    "WARN",
                    "ai",
                    &format!(
                        "Could not check for a leftover API key of profile '{profile_id}': {err}"
                    ),
                );
                Ok(())
            }
            Ok(()) => Ok(()),
        }
    }

    pub async fn delete_ai_profile(&self, profile_id: &str) -> Result<(), ErrorDetail> {
        // Keep the profile if its key cannot be removed, so that the operator can try again
        let recorded = self.ai_key_is_recorded(profile_id)?;
        self.delete_ai_key(profile_id, recorded).await?;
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
            &format!("Stored API key in the system key store for profile '{profile_id}'."),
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
        let recorded = self.ai_key_is_recorded(profile_id)?;
        self.delete_ai_key(profile_id, recorded).await?;

        self.storage
            .update_ai_profile_key_metadata(profile_id, false, None, None)
            .map_err(|e| ErrorDetail::new("STORAGE_ERROR", e.to_string(), None, false, None))?;

        self.diagnostics.record(
            "INFO",
            "ai",
            &format!("Cleared API key from the system key store for profile '{profile_id}'."),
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

    /// The profile and key are stored apart. If the profile changes while they are read, the key may
    /// belong to another server than the address.
    pub(crate) async fn ai_profile_with_key(
        &self,
        profile_id: &str,
    ) -> Result<(AiProviderProfile, Option<ApiKeySecret>), ErrorDetail> {
        let read = || {
            self.storage
                .get_ai_profile(profile_id)
                .map_err(|e| ErrorDetail::new("STORAGE_ERROR", e.to_string(), None, false, None))?
                .ok_or_else(|| {
                    ErrorDetail::new("NOT_FOUND", "AI profile not found.", Some(404), false, None)
                })
        };
        let profile = read()?;
        // A key that is not recorded may have been left behind for another server
        let uses_key = profile.has_api_key && profile.auth_mode != AiAuthMode::None;
        let secret = if uses_key {
            load_secret_async(Arc::clone(&self.ai_secrets), profile.id.clone())
                .await
                .map_err(|e| e.to_error_detail())?
        } else {
            None
        };
        let now = read()?;
        if now.base_url != profile.base_url || now.updated_at != profile.updated_at {
            return Err(ErrorDetail::new(
                "AI_PROFILE_CHANGED",
                "The AI profile was changed at the same moment, so nothing was sent.",
                Some(409),
                true,
                Some("Try again.".into()),
            ));
        }
        if uses_key && secret.is_none() {
            return Err(ErrorDetail::new(
                "AI_KEY_MISSING",
                "The saved API key of this profile is no longer in the system key store, so nothing was sent.",
                None,
                false,
                Some("Enter the key again in Settings.".into()),
            ));
        }
        Ok((profile, secret))
    }

    pub async fn test_ai_connection(
        &self,
        profile_id: &str,
    ) -> Result<AiConnectionTestResult, ErrorDetail> {
        let (profile, secret) = self.ai_profile_with_key(profile_id).await?;
        let guard = self.build_network_guard().await;
        Ok(self
            .ai_provider
            .test_connection(&profile, secret, &guard)
            .await)
    }

    pub async fn list_ai_models(&self, profile_id: &str) -> Result<AiModelsResult, ErrorDetail> {
        let (profile, secret) = self.ai_profile_with_key(profile_id).await?;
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
        let mut settings = self.get_ai_settings();
        if let Some(limit) = req.max_context_tokens {
            settings.max_context_tokens = limit;
        }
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
        let mut user_prompt = req.user_prompt.clone();
        let mut known_names = Vec::new();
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
                            let app = owner.app.as_deref().unwrap_or("name not known");
                            lines.push(format!("GitOps owner: {} ({app})", owner.tool));
                            if let Some(source) = owner.created_from {
                                lines.push(format!("Created from: {source}"));
                            }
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
                                    if c.restarts > 1 {
                                        lines.push(
                                            "    how the runs before that one ended is not known"
                                                .into(),
                                        );
                                    }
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
                            lines.push("There are no Events for this resource now. A cluster deletes them after some time, by default 1 hour, so this says nothing about earlier.".into());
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
                AiAttachmentSpec::NamespaceAccess { namespace } => {
                    let access = self
                        .namespace_access(&req.context_id, req.generation, &namespace)
                        .await;
                    att_inputs.push(ContextAttachmentInput {
                        id: format!("access-{idx}"),
                        label: format!("Access rights in namespace {namespace}"),
                        kind: "access".into(),
                        priority: 0,
                        raw_text: access.text,
                        raw_json: None,
                        log_seqs: Vec::new(),
                        event_reasons: Vec::new(),
                        resource_refs: access.refs,
                    });
                }
                AiAttachmentSpec::ClusterOverview { scope, overview } => {
                    att_inputs.push(ContextAttachmentInput {
                        id: format!("overview-{idx}"),
                        label: "Cluster overview".into(),
                        kind: "overview".into(),
                        priority: 0,
                        raw_text: overview_text(&overview, &scope),
                        raw_json: None,
                        log_seqs: Vec::new(),
                        event_reasons: Vec::new(),
                        resource_refs: Vec::new(),
                    });
                }
                AiAttachmentSpec::Gpu {
                    pod,
                    nodes,
                    cluster,
                    live,
                } => {
                    let evidence = GpuEvidence {
                        pod: pod.as_deref(),
                        nodes: &nodes,
                        cluster: cluster.as_ref(),
                        live: live.as_ref(),
                    };
                    att_inputs.push(ContextAttachmentInput {
                        id: format!("gpu-{idx}"),
                        label: "GPU data".into(),
                        kind: "gpu".into(),
                        priority: 1,
                        raw_text: evidence.text(),
                        raw_json: None,
                        log_seqs: Vec::new(),
                        event_reasons: Vec::new(),
                        resource_refs: evidence
                            .refs()
                            .into_iter()
                            .map(|r| (r.kind, r.name, r.namespace))
                            .collect(),
                    });
                }
                AiAttachmentSpec::Incidents { findings } => {
                    let (raw_text, shown, found) = findings_text(&findings);
                    let is_event = |source: &str| source.eq_ignore_ascii_case("Event");
                    att_inputs.push(ContextAttachmentInput {
                        id: format!("incidents-{idx}"),
                        label: format!("Incidents ({found})"),
                        kind: "incidents".into(),
                        priority: 1,
                        raw_text,
                        raw_json: None,
                        log_seqs: Vec::new(),
                        event_reasons: shown
                            .iter()
                            .flat_map(|f| f.evidence.iter().take(MAX_EVIDENCE))
                            .filter(|e| is_event(&e.source))
                            .map(|e| e.field.clone())
                            .collect(),
                        resource_refs: shown
                            .iter()
                            .map(|f| &f.target)
                            .map(|r| (r.kind.clone(), r.name.clone(), r.namespace.clone()))
                            .collect(),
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
                    lines.extend(left_out(upstream.len(), 40));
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
                    lines.extend(left_out(downstream.len(), 40));
                    if !neighbor_summaries.is_empty() {
                        lines.push("Neighbor states:".into());
                        for ns in neighbor_summaries.iter().take(30) {
                            lines.push(format!("  - {ns}"));
                        }
                        lines.extend(left_out(neighbor_summaries.len(), 30));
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
                AiAttachmentSpec::Conversation { turns } => {
                    user_prompt = refer_to_answer(&user_prompt, turns.len());
                    known_names.extend(turns.iter().flat_map(|t| t.hidden_names.clone()));
                    att_inputs.push(ContextAttachmentInput {
                        id: format!("conversation-{idx}"),
                        label: "Earlier questions and answers".into(),
                        kind: "conversation".into(),
                        priority: 1,
                        raw_text: conversation_text(&turns),
                        raw_json: None,
                        log_seqs: Vec::new(),
                        event_reasons: Vec::new(),
                        resource_refs: Vec::new(),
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
            &user_prompt,
            &known_names,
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

        let (profile, secret) = self.ai_profile_with_key(&manifest.profile_id).await?;
        if profile.base_url != staged.base_url {
            return Err(ErrorDetail::new(
                "AI_ENDPOINT_CHANGED",
                "The AI profile now uses a different address from the one you reviewed, so nothing was sent.",
                Some(409),
                true,
                Some("Prepare the prompt again and check where it goes.".into()),
            ));
        }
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
            let (tx, mut rx) = mpsc::unbounded_channel::<String>();
            let emit_coalesce = Arc::clone(&emit);
            let sid_c = sid.clone();
            let mid_c = manifest.manifest_id.clone();
            let cid_c = manifest.context_id.clone();
            let gen_c = manifest.generation;

            let forwarder = tokio::spawn(async move {
                let mut cur_seq = seq;
                let mut pending_text = String::new();
                let mut partial_all = String::new();
                let mut ticker = tokio::time::interval(COALESCE_INTERVAL);
                ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

                loop {
                    tokio::select! {
                        maybe = rx.recv() => {
                            match maybe {
                                Some(text) => {
                                    partial_all.push_str(&text);
                                    pending_text.push_str(&text);
                                    if pending_text.len() >= COALESCE_BYTES {
                                        let text = std::mem::take(&mut pending_text);
                                        emit_coalesce(AiStreamEnvelope {
                                            stream_id: sid_c.clone(),
                                            manifest_id: mid_c.clone(),
                                            context_id: cid_c.clone(),
                                            generation: gen_c,
                                            seq: cur_seq,
                                            payload: AiStreamPayload::Delta { text },
                                        });
                                        cur_seq += 1;
                                    }
                                }
                                None => {
                                    if !pending_text.is_empty() {
                                        let text = std::mem::take(&mut pending_text);
                                        emit_coalesce(AiStreamEnvelope {
                                            stream_id: sid_c.clone(),
                                            manifest_id: mid_c.clone(),
                                            context_id: cid_c.clone(),
                                            generation: gen_c,
                                            seq: cur_seq,
                                            payload: AiStreamPayload::Delta { text },
                                        });
                                        cur_seq += 1;
                                    }
                                    break;
                                }
                            }
                        }
                        _ = ticker.tick() => {
                            if !pending_text.is_empty() {
                                let text = std::mem::take(&mut pending_text);
                                emit_coalesce(AiStreamEnvelope {
                                    stream_id: sid_c.clone(),
                                    manifest_id: mid_c.clone(),
                                    context_id: cid_c.clone(),
                                    generation: gen_c,
                                    seq: cur_seq,
                                    payload: AiStreamPayload::Delta { text },
                                });
                                cur_seq += 1;
                            }
                        }
                    }
                }
                (cur_seq, partial_all)
            });

            let started = Instant::now();
            let stream_res = provider
                .stream_chat_completion(
                    &profile,
                    secret,
                    &bundle.system_prompt,
                    &bundle.user_message,
                    cancel.clone(),
                    &net_guard,
                    |text| {
                        let _ = tx.send(text);
                    },
                )
                .await;

            drop(tx);
            let (final_seq, partial_text) = forwarder.await.unwrap_or((seq, String::new()));

            let target = bundle.default_target.as_ref();
            let attachment_kinds: Vec<String> = manifest
                .attachments
                .iter()
                .filter(|a| a.included)
                .map(|a| a.kind.clone())
                .collect();
            let mut details = AiRequestDetails {
                target: target.map(|t| format!("{}/{}", t.kind, t.name)),
                profile_name: profile.name.clone(),
                model: profile.model.clone(),
                endpoint_class: profile.endpoint_class,
                egress_policy: policy,
                pseudonymized: manifest.scrub_network_and_pii,
                attachment_kinds,
                context_bytes: manifest.total_bytes,
                redactions: manifest.redaction_stats.total(),
                duration_ms: started.elapsed().as_millis() as u64,
                end: None,
                usage: None,
                citations: None,
            };
            let record = |outcome: &str, error: Option<String>, details: AiRequestDetails| {
                let note = match outcome {
                    "cancelled" | "failed" => format!(" {outcome}"),
                    _ => String::new(),
                };
                let tokens = details
                    .usage
                    .as_ref()
                    .and_then(|u| u.total_tokens)
                    .map(|t| format!(", {t} tokens"))
                    .unwrap_or_default();
                let _ = storage.record_activity(&ActivityEntry {
                    id: Uuid::new_v4().to_string(),
                    timestamp: Utc::now(),
                    context_id: manifest.context_id.as_str().to_string(),
                    namespace: target.and_then(|t| t.namespace.clone()),
                    kind: "AiAssistant".into(),
                    name: manifest.endpoint_host.clone(),
                    action: manifest.task_kind.label().into(),
                    summary: format!(
                        "{} via '{}' ({}, {:?}){note} - {} attachments, {} bytes, {} redactions{tokens}",
                        manifest.task_kind.label(),
                        details.profile_name,
                        details.model,
                        details.endpoint_class,
                        details.attachment_kinds.len(),
                        details.context_bytes,
                        details.redactions,
                    ),
                    outcome: outcome.into(),
                    error_message: error,
                    correlation_id: Uuid::new_v4().to_string(),
                    ai: Some(details),
                });
            };

            match stream_res {
                Ok(outcome) => {
                    let structured = parse_and_verify_analysis(
                        &outcome.full_text,
                        &outcome.structured_mode_used,
                        &bundle.citation_index,
                        bundle.default_target.as_ref(),
                        &manifest.context_id,
                        &manifest.hidden_names,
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
                    details.duration_ms = outcome.duration_ms;
                    details.end = Some(outcome.end);
                    details.usage = outcome.usage.clone();
                    details.citations = Some(structured.citations.len());
                    let recorded = if incomplete.is_some() {
                        "partial"
                    } else {
                        "succeeded"
                    };
                    record(recorded, incomplete, details);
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
                Err(wackops_ai::AiError::Cancelled) => {
                    record("cancelled", None, details);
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
                    let stored = err.stored_message();
                    diagnostics.record(
                        "WARN",
                        "ai",
                        &format!(
                            "AI stream failed ({:?}) on host '{}': {}",
                            state, manifest.endpoint_host, stored
                        ),
                    );
                    if let wackops_ai::AiError::NoAnswer { end, usage, .. } = err {
                        details.end = Some(end);
                        details.usage = usage;
                    }
                    record("failed", Some(stored), details);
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

const MAX_EVIDENCE: usize = 4;

/// Active incidents first, then warnings about problems that are over, and how many there are of
/// both. Hygiene advice is not listed.
fn findings_text(findings: &[IncidentFinding]) -> (String, Vec<&IncidentFinding>, usize) {
    const MAX_ACTIVE: usize = 25;
    const MAX_PAST: usize = 8;
    /// The evidence of more incidents would take the room of other incidents.
    const WITH_EVIDENCE: usize = 10;
    let count = |category| findings.iter().filter(|f| f.category == category).count();
    let (active, past) = (
        count(FindingCategory::Incident),
        count(FindingCategory::Past),
    );
    // The total comes first, because a long list is cut at its end
    let mut lines = vec![format!(
        "Found: {active} active incidents, {past} recent warnings about problems that are over. The most urgent come first."
    )];
    let mut shown = Vec::new();
    for (category, heading, max) in [
        (FindingCategory::Incident, "Active now:", MAX_ACTIVE),
        (
            FindingCategory::Past,
            "Over, but warned about recently:",
            MAX_PAST,
        ),
    ] {
        let of_category: Vec<_> = findings.iter().filter(|f| f.category == category).collect();
        if of_category.is_empty() {
            continue;
        }
        lines.push(heading.to_string());
        for f in of_category.iter().take(max) {
            let namespace = f.target.namespace.as_deref().unwrap_or("<cluster>");
            lines.push(format!(
                "- [{:?}] [{}/{}] in {namespace}: {} (x{}): {}",
                f.severity, f.target.kind, f.target.name, f.title, f.occurrence_count, f.summary
            ));
            let evidence = if shown.len() < WITH_EVIDENCE {
                MAX_EVIDENCE
            } else {
                0
            };
            for e in f.evidence.iter().take(evidence) {
                lines.push(format!(
                    "    evidence({}.{}): {}",
                    e.source, e.field, e.message
                ));
            }
            shown.push(*f);
        }
        lines.extend(left_out(of_category.len(), max));
    }
    (lines.join("\n"), shown, active + past)
}

fn overview_text(overview: &HomeOverview, scope: &NamespaceScope) -> String {
    let count = |n: Option<usize>| n.map_or("unknown".into(), |n| n.to_string());
    let read = |name: &str, state: RequestState, text: String| match state {
        RequestState::Live | RequestState::Refreshing => format!("{name}: {text}"),
        RequestState::Stale => format!("{name}: {text} (old, the latest read failed)"),
        _ => format!("{name}: could not be read"),
    };
    let other = |name: &str, total: Option<usize>, degraded: Option<usize>| {
        let unread = overview.workloads_unread.iter().any(|kind| kind == name);
        let state = match total {
            None => RequestState::Error,
            Some(_) if unread => RequestState::Stale,
            Some(_) => RequestState::Live,
        };
        let text = match degraded {
            Some(degraded) => format!("{degraded} of {} degraded", count(total)),
            None => format!("{}, their health was not checked", count(total)),
        };
        read(name, state, text)
    };
    let mut lines = vec![
        format!("Scope: {}", scope.label()),
        format!(
            "Kubernetes: {}",
            overview.kubernetes_version.as_deref().unwrap_or("unknown")
        ),
        read(
            "Nodes",
            overview.nodes_state,
            format!(
                "{} of {} ready",
                count(overview.nodes_ready),
                count(overview.nodes_total)
            ),
        ),
        read(
            "Pods",
            overview.pods_state,
            format!(
                "{} (running {}, pending {}, failing {}, completed {})",
                count(overview.pods_total),
                count(overview.pods_running),
                count(overview.pods_pending),
                count(overview.pods_failing),
                count(overview.pods_succeeded)
            ),
        ),
        read(
            "Deployments",
            overview.workloads_state,
            format!(
                "{} of {} degraded",
                count(overview.workloads_degraded),
                count(overview.workloads_total)
            ),
        ),
        other(
            "StatefulSets",
            overview.statefulsets_total,
            overview.statefulsets_degraded,
        ),
        other(
            "DaemonSets",
            overview.daemonsets_total,
            overview.daemonsets_degraded,
        ),
        other("CronJobs", overview.cronjobs_total, None),
    ];
    if let Some(gpus) = &overview.gpus {
        let amount = |n: Option<i64>| n.map_or("unknown".into(), |n| n.to_string());
        let totals = gpus.totals.as_ref();
        lines.push(format!(
            "GPUs: {} on {} nodes, requested {}, GPU Pods that wait for a node: {}",
            amount(totals.map(|t| t.allocatable)),
            gpus.gpu_nodes,
            amount(totals.and_then(|t| t.requested)),
            count(gpus.waiting.map(|w| w.pods))
        ));
        lines.push(match gpus.services {
            Some(s) => format!("AI services: {} of {} ready", s.ready, s.total),
            None => "AI services: not all could be read".into(),
        });
    }
    if !overview.incidents_unread.is_empty() {
        lines.push(format!(
            "Incidents may be missing, because these could not be read: {}",
            overview.incidents_unread.join(", ")
        ));
    }
    if !overview.top_hygiene_rules.is_empty() {
        lines.push("Most frequent hygiene advice (risks, not failures):".into());
        for rule in &overview.top_hygiene_rules {
            lines.push(format!("  - {} (x{})", rule.title, rule.count));
        }
    }
    lines.join("\n")
}

/// Says that a list was cut, so that the AI does not take it for complete.
pub(crate) fn left_out(total: usize, shown: usize) -> Option<String> {
    (total > shown).then(|| format!("  - ({} more, not listed)", total - shown))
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

#[cfg(test)]
mod tests {
    use super::{NamespaceScope, findings_text, left_out, overview_text};
    use serde_json::json;
    use wackops_domain::{HomeOverview, IncidentFinding};

    fn finding(category: &str, name: &str) -> IncidentFinding {
        serde_json::from_value(json!({
            "id": name, "category": category, "severity": "critical", "title": "Crash",
            "summary": "It restarts", "guidance": "", "isHeuristicAdvice": false,
            "firstSeen": null, "lastSeen": null, "occurrenceCount": 3,
            "target": {
                "contextId": "c", "apiVersion": "v1", "kind": "Pod", "plural": "pods",
                "namespace": "shop", "name": name, "uid": name, "resourceVersion": null
            },
            "evidence": [{ "source": "Event", "field": "BackOff", "message": "m", "observedAt": null }]
        }))
        .unwrap()
    }

    #[test]
    fn findings_say_what_is_over_and_what_is_not_listed() {
        let mut findings = vec![finding("past", "old"), finding("hygiene", "advice")];
        findings.extend((0..30).map(|i| finding("incident", &format!("api-{i}"))));
        let (text, shown, found) = findings_text(&findings);
        assert!(text.starts_with("Found: 30 active incidents, 1 recent warnings about"));
        assert!(text.contains("\nActive now:\n- [Critical] [Pod/api-0] in shop: Crash (x3): It"));
        assert_eq!(text.matches("evidence(").count(), 10);
        assert!(text.contains("evidence(Event.BackOff): m"));
        assert!(text.contains(
            "(5 more, not listed)\nOver, but warned about recently:\n- [Critical] [Pod/old]"
        ));
        assert!(!text.contains("advice"));
        assert_eq!((shown.len(), found), (26, 31));
        assert!(
            findings_text(&[])
                .0
                .starts_with("Found: 0 active incidents, 0 recent")
        );
    }

    #[test]
    fn an_overview_never_shows_unknown_as_a_number() {
        let mut overview: HomeOverview = serde_json::from_value(json!({
            "contextId": "c", "contextName": "n", "isDemo": false, "kubernetesVersion": "v1.31.0",
            "connectionState": "live", "lastContactAt": null,
            "nodesState": "unauthorized", "nodesTotal": 0, "nodesReady": 0,
            "podsState": "live", "podsTotal": 9, "podsRunning": 7, "podsSucceeded": null,
            "podsFailing": 2, "podsPending": 0,
            "workloadsState": "stale", "workloadsTotal": 4, "workloadsDegraded": 1, "statefulsetsTotal": 6, "statefulsetsDegraded": 2,
            "daemonsetsTotal": 3, "daemonsetsDegraded": 0, "workloadsUnread": ["DaemonSets", "CronJobs"],
            "eventsState": "live", "warningEvents": [], "recentActivity": [],
            "incidentsUnread": ["Nodes"], "incidentCount": 1, "hygieneCount": 5,
            "topHygieneRules": [{ "ruleKey": "r", "title": "No memory limit", "count": 5 }],
            "gpus": null
        }))
        .unwrap();
        let scope = NamespaceScope::Single {
            namespace: "shop".into(),
        };
        let text = overview_text(&overview, &scope);
        for line in [
            "Scope: shop",
            "Nodes: could not be read",
            "Pods: 9 (running 7, pending 0, failing 2, completed unknown)",
            "Deployments: 1 of 4 degraded (old, the latest read failed)",
            "StatefulSets: 2 of 6 degraded",
            "DaemonSets: 0 of 3 degraded (old, the latest read failed)",
            "CronJobs: could not be read",
            "Incidents may be missing, because these could not be read: Nodes",
            "  - No memory limit (x5)",
        ] {
            assert!(text.lines().any(|l| l == line), "{line}\n{text}");
        }
        assert!(!text.contains("GPU"));

        overview.gpus = Some(
            serde_json::from_value(json!({
                "totals": null, "gpuNodes": 1, "units": [], "waiting": { "pods": 2, "gpus": 2 },
                "services": { "total": 3, "ready": 1 }
            }))
            .unwrap(),
        );
        let text = overview_text(&overview, &scope);
        assert!(text.contains(
            "GPUs: unknown on 1 nodes, requested unknown, GPU Pods that wait for a node: 2"
        ));
        assert!(text.contains("AI services: 1 of 3 ready"));
    }

    #[test]
    fn a_cut_list_says_how_much_is_missing() {
        assert_eq!(left_out(40, 40), None);
        assert_eq!(left_out(102, 40).unwrap(), "  - (62 more, not listed)");
    }
}
