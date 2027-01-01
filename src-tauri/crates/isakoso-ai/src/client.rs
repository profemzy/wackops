use crate::capabilities::{CapabilityCache, StructuredTier};
use crate::credentials::ApiKeySecret;
use crate::sse::{SseParsedEvent, SseParser};
use crate::{
    AiError, canonicalize_ip, classify_ip, enforce_scheme_policy, ensure_rustls_ring_provider,
    normalize_base_url,
};
use futures::StreamExt;
use isakoso_diagnostics::redact_text;
use isakoso_domain::{
    AiAnswerEnd, AiAuthMode, AiConnectionTestResult, AiEndpointClass, AiModelInfo, AiModelsResult,
    AiProviderProfile, AiProxyMode, AiTokenUsage, RequestState,
};
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue};
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::net::lookup_host;
use tokio_util::sync::CancellationToken;
use url::Url;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const STREAM_IDLE_TIMEOUT: Duration = Duration::from_secs(45);
const TOTAL_STREAM_TIMEOUT: Duration = Duration::from_secs(600);
pub const MAX_OUTPUT_TOKENS: u32 = 16384;
const MAX_RETRY_AFTER_SECS: u64 = 15;

#[derive(Debug, Clone, Default)]
pub struct NetworkGuardContext {
    pub blocked_loopback_ports: Vec<u16>,
    pub blocked_k8s_servers: Vec<(String, u16)>,
}

#[derive(Debug, Clone)]
pub struct StreamDeltaChunk {
    pub text: Option<String>,
    pub reasoning: Option<String>,
}

#[derive(Debug, Clone)]
pub struct StreamCompletionOutcome {
    pub full_text: String,
    pub full_reasoning: String,
    pub usage: Option<AiTokenUsage>,
    pub structured_mode_used: String,
    pub end: AiAnswerEnd,
    pub duration_ms: u64,
}

#[derive(Default)]
pub struct OpenAiCompatProvider {
    capabilities: Arc<CapabilityCache>,
}

impl OpenAiCompatProvider {
    pub fn new() -> Self {
        ensure_rustls_ring_provider();
        Self {
            capabilities: Arc::new(CapabilityCache::new()),
        }
    }

    pub fn clear_profile_capabilities(&self, profile_id: &str) {
        self.capabilities.clear_profile(profile_id);
    }

    pub async fn resolve_and_validate_endpoint(
        &self,
        raw_url: &str,
        allow_insecure_lan_http: bool,
        guard: &NetworkGuardContext,
    ) -> Result<(Url, AiEndpointClass, String, Vec<SocketAddr>), AiError> {
        let url = normalize_base_url(raw_url)?;
        let raw_host = url
            .host_str()
            .ok_or_else(|| AiError::InvalidConfig("Base URL has no host.".into()))?;
        // Strip IPv6 brackets (e.g. "[::1]" -> "::1") so DNS lookup, IP parsing, and reqwest pinning work
        let host = raw_host
            .trim_start_matches('[')
            .trim_end_matches(']')
            .to_string();
        let port = url
            .port_or_known_default()
            .ok_or_else(|| AiError::InvalidConfig("Unable to determine endpoint port.".into()))?;

        for (k_host, k_port) in &guard.blocked_k8s_servers {
            let k_clean = k_host.trim_start_matches('[').trim_end_matches(']');
            if k_clean.eq_ignore_ascii_case(&host) && *k_port == port {
                return Err(AiError::PolicyBlocked(
                    "AI endpoint host:port matches an active Kubernetes API server and is blocked."
                        .into(),
                ));
            }
        }

        let resolved: Vec<SocketAddr> = if let Ok(ip) = host.parse::<std::net::IpAddr>() {
            vec![SocketAddr::new(ip, port)]
        } else {
            lookup_host((host.as_str(), port))
                .await
                .map_err(|e| AiError::Offline(format!("DNS lookup failed for '{host}': {e}")))?
                .collect()
        };

        if resolved.is_empty() {
            return Err(AiError::Offline(format!(
                "DNS lookup returned no addresses for '{host}'."
            )));
        }

        let mut worst_class = AiEndpointClass::Loopback;
        let mut pinned = Vec::with_capacity(resolved.len());

        for addr in resolved {
            let canon_ip = canonicalize_ip(addr.ip());
            let class = classify_ip(canon_ip)?;
            if class == AiEndpointClass::Loopback && guard.blocked_loopback_ports.contains(&port) {
                return Err(AiError::PolicyBlocked(format!(
                    "Loopback port {port} matches an active Ìṣàkóso port-forward and is blocked."
                )));
            }
            for (k_host, k_port) in &guard.blocked_k8s_servers {
                let k_clean = k_host.trim_start_matches('[').trim_end_matches(']');
                if let Ok(k_ip) = k_clean.parse::<std::net::IpAddr>()
                    && canonicalize_ip(k_ip) == canon_ip
                    && *k_port == port
                {
                    return Err(AiError::PolicyBlocked(
                        "AI endpoint resolved IP:port matches an active Kubernetes API server."
                            .into(),
                    ));
                }
            }
            if class > worst_class {
                worst_class = class;
            }
            pinned.push(SocketAddr::new(canon_ip, port));
        }

        enforce_scheme_policy(&url, worst_class, allow_insecure_lan_http)?;
        Ok((url, worst_class, host, pinned))
    }

    fn build_http_client(
        &self,
        profile: &AiProviderProfile,
        host: &str,
        endpoint_class: AiEndpointClass,
        pinned: &[SocketAddr],
        guard: &NetworkGuardContext,
    ) -> Result<reqwest::Client, AiError> {
        ensure_rustls_ring_provider();
        let mut builder = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(CONNECT_TIMEOUT)
            .min_tls_version(reqwest::tls::Version::TLS_1_2);

        // Pin DNS-resolved addresses for domain hosts (IP literals already connect directly)
        if host.parse::<std::net::IpAddr>().is_err() {
            builder = builder.resolve_to_addrs(host, pinned);
        }

        // Force .no_proxy() on loopback so corporate proxies never hijack localhost Ollama/vLLM
        if endpoint_class == AiEndpointClass::Loopback {
            builder = builder.no_proxy();
        } else {
            match &profile.proxy_mode {
                AiProxyMode::System => {}
                AiProxyMode::Direct => {
                    builder = builder.no_proxy();
                }
                AiProxyMode::Custom { url } => {
                    validate_custom_proxy_url(url.trim(), guard)?;
                    let proxy = reqwest::Proxy::all(url.trim()).map_err(|e| {
                        AiError::InvalidConfig(format!("Invalid custom proxy URL: {e}"))
                    })?;
                    builder = builder.proxy(proxy);
                }
            }
        }

        if let Some(ref cert_path) = profile.ca_cert_path {
            let trimmed = cert_path.trim();
            if !trimmed.is_empty() {
                let pem = std::fs::read(trimmed).map_err(|e| {
                    AiError::InvalidConfig(format!("Cannot read CA certificate PEM '{trimmed}': {e}"))
                })?;
                let certs = reqwest::Certificate::from_pem_bundle(&pem).map_err(|e| {
                    AiError::InvalidConfig(format!("Invalid PEM certificate bundle '{trimmed}': {e}"))
                })?;
                builder = builder.tls_certs_merge(certs);
            }
        }

        builder
            .build()
            .map_err(|e| AiError::InvalidConfig(format!("Failed to initialize HTTP client: {e}")))
    }

    fn build_headers(
        &self,
        auth_mode: &AiAuthMode,
        secret: Option<&ApiKeySecret>,
    ) -> Result<HeaderMap, AiError> {
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));

        match auth_mode {
            AiAuthMode::None => {}
            AiAuthMode::Bearer => {
                if let Some(sec) = secret {
                    let mut val = HeaderValue::from_str(&format!("Bearer {}", sec.expose_secret()))
                        .map_err(|_| {
                            AiError::InvalidConfig("API key contains invalid HTTP header bytes.".into())
                        })?;
                    val.set_sensitive(true);
                    headers.insert(AUTHORIZATION, val);
                }
            }
            AiAuthMode::ApiKeyHeader { header_name } => {
                let hname = HeaderName::from_bytes(header_name.trim().as_bytes()).map_err(|_| {
                    AiError::InvalidConfig(format!("Invalid custom auth header name '{header_name}'."))
                })?;
                if let Some(sec) = secret {
                    let mut val = HeaderValue::from_str(sec.expose_secret()).map_err(|_| {
                        AiError::InvalidConfig("API key contains invalid HTTP header bytes.".into())
                    })?;
                    val.set_sensitive(true);
                    headers.insert(hname, val);
                }
            }
        }
        Ok(headers)
    }

    pub async fn list_models(
        &self,
        profile: &AiProviderProfile,
        secret: Option<ApiKeySecret>,
        guard: &NetworkGuardContext,
    ) -> AiModelsResult {
        let started = Instant::now();
        let (base_url, class, host, pinned) = match self
            .resolve_and_validate_endpoint(&profile.base_url, profile.allow_insecure_lan_http, guard)
            .await
        {
            Ok(v) => v,
            Err(e) => {
                return AiModelsResult {
                    state: e.to_request_state(),
                    models: Vec::new(),
                    manual_override_recommended: true,
                    note: None,
                    error: Some(e.to_error_detail()),
                    duration_ms: started.elapsed().as_millis() as u64,
                };
            }
        };

        let client = match self.build_http_client(profile, &host, class, &pinned, guard) {
            Ok(c) => c,
            Err(e) => {
                return AiModelsResult {
                    state: e.to_request_state(),
                    models: Vec::new(),
                    manual_override_recommended: true,
                    note: None,
                    error: Some(e.to_error_detail()),
                    duration_ms: started.elapsed().as_millis() as u64,
                };
            }
        };

        let headers = match self.build_headers(&profile.auth_mode, secret.as_ref()) {
            Ok(h) => h,
            Err(e) => {
                return AiModelsResult {
                    state: e.to_request_state(),
                    models: Vec::new(),
                    manual_override_recommended: true,
                    note: None,
                    error: Some(e.to_error_detail()),
                    duration_ms: started.elapsed().as_millis() as u64,
                };
            }
        };
        drop(secret);

        let models_url = format!("{}/models", base_url.as_str().trim_end_matches('/'));
        let resp = match tokio::time::timeout(
            Duration::from_secs(profile.first_byte_timeout_secs.clamp(5, 60)),
            client.get(&models_url).headers(headers).send(),
        )
        .await
        {
            Ok(Ok(r)) => r,
            Ok(Err(e)) => {
                let err = map_reqwest_error(e);
                return AiModelsResult {
                    state: err.to_request_state(),
                    models: Vec::new(),
                    manual_override_recommended: true,
                    note: None,
                    error: Some(err.to_error_detail()),
                    duration_ms: started.elapsed().as_millis() as u64,
                };
            }
            Err(_) => {
                let err = AiError::Timeout("Timed out waiting for /models response.".into());
                return AiModelsResult {
                    state: err.to_request_state(),
                    models: Vec::new(),
                    manual_override_recommended: true,
                    note: None,
                    error: Some(err.to_error_detail()),
                    duration_ms: started.elapsed().as_millis() as u64,
                };
            }
        };

        let status = resp.status();
        if status.is_redirection() {
            let err = AiError::PolicyBlocked(
                "HTTP redirect blocked on /models to protect credentials.".into(),
            );
            return AiModelsResult {
                state: err.to_request_state(),
                models: Vec::new(),
                manual_override_recommended: true,
                note: None,
                error: Some(err.to_error_detail()),
                duration_ms: started.elapsed().as_millis() as u64,
            };
        }

        let body_text = resp.text().await.unwrap_or_default();
        if status.as_u16() == 404 || status.as_u16() == 405 {
            return AiModelsResult {
                state: RequestState::Live,
                models: Vec::new(),
                manual_override_recommended: true,
                note: Some(
                    "Endpoint does not expose /models; enter the model ID manually.".into(),
                ),
                error: None,
                duration_ms: started.elapsed().as_millis() as u64,
            };
        }
        if !status.is_success() {
            let err = map_http_status_error(status.as_u16(), None, &body_text);
            return AiModelsResult {
                state: err.to_request_state(),
                models: Vec::new(),
                manual_override_recommended: status.as_u16() == 403,
                note: if status.as_u16() == 403 {
                    Some("Listing /models is restricted; you can still enter a model ID manually.".into())
                } else {
                    None
                },
                error: Some(err.to_error_detail()),
                duration_ms: started.elapsed().as_millis() as u64,
            };
        }

        let models = parse_models_response(&body_text);
        AiModelsResult {
            state: RequestState::Live,
            manual_override_recommended: models.is_empty(),
            note: if models.is_empty() {
                Some("Endpoint returned an empty model list; enter a model ID manually.".into())
            } else {
                None
            },
            models,
            error: None,
            duration_ms: started.elapsed().as_millis() as u64,
        }
    }

    pub async fn test_connection(
        &self,
        profile: &AiProviderProfile,
        secret: Option<ApiKeySecret>,
        guard: &NetworkGuardContext,
    ) -> AiConnectionTestResult {
        let started = Instant::now();
        let (base_url, class, host, pinned) = match self
            .resolve_and_validate_endpoint(&profile.base_url, profile.allow_insecure_lan_http, guard)
            .await
        {
            Ok(v) => v,
            Err(e) => {
                return AiConnectionTestResult {
                    state: e.to_request_state(),
                    endpoint_class: profile.endpoint_class,
                    normalized_base_url: profile.base_url.clone(),
                    resolved_host: String::new(),
                    model_checked: profile.model.clone(),
                    models_endpoint_supported: false,
                    chat_probe_ok: false,
                    latency_ms: started.elapsed().as_millis() as u64,
                    message: e.to_string(),
                    error: Some(e.to_error_detail()),
                };
            }
        };

        let models_res = self.list_models(profile, secret.clone(), guard).await;
        let models_ok = models_res.state == RequestState::Live && !models_res.models.is_empty();
        let models_is_403 = models_res
            .error
            .as_ref()
            .and_then(|e| e.http_status)
            == Some(403);
        if (models_res.state == RequestState::Unauthorized && !models_is_403)
            || models_res.state == RequestState::Offline
        {
            return AiConnectionTestResult {
                state: models_res.state,
                endpoint_class: class,
                normalized_base_url: base_url.to_string(),
                resolved_host: host,
                model_checked: profile.model.clone(),
                models_endpoint_supported: false,
                chat_probe_ok: false,
                latency_ms: started.elapsed().as_millis() as u64,
                message: models_res
                    .error
                    .as_ref()
                    .map(|e| e.message.clone())
                    .unwrap_or_else(|| "Connection test failed.".into()),
                error: models_res.error,
            };
        }

        // Probe /chat/completions with a minimal 1-token non-streaming request
        let client = match self.build_http_client(profile, &host, class, &pinned, guard) {
            Ok(c) => c,
            Err(e) => {
                return AiConnectionTestResult {
                    state: e.to_request_state(),
                    endpoint_class: class,
                    normalized_base_url: base_url.to_string(),
                    resolved_host: host,
                    model_checked: profile.model.clone(),
                    models_endpoint_supported: models_ok,
                    chat_probe_ok: false,
                    latency_ms: started.elapsed().as_millis() as u64,
                    message: e.to_string(),
                    error: Some(e.to_error_detail()),
                };
            }
        };
        let headers = match self.build_headers(&profile.auth_mode, secret.as_ref()) {
            Ok(h) => h,
            Err(e) => {
                return AiConnectionTestResult {
                    state: e.to_request_state(),
                    endpoint_class: class,
                    normalized_base_url: base_url.to_string(),
                    resolved_host: host,
                    model_checked: profile.model.clone(),
                    models_endpoint_supported: models_ok,
                    chat_probe_ok: false,
                    latency_ms: started.elapsed().as_millis() as u64,
                    message: e.to_string(),
                    error: Some(e.to_error_detail()),
                };
            }
        };
        drop(secret);

        let chat_url = format!("{}/chat/completions", base_url.as_str().trim_end_matches('/'));
        let caps = self
            .capabilities
            .get(&profile.id, &profile.model, profile.structured_output_mode);
        let mut body = json!({
            "model": profile.model,
            "messages": [
                { "role": "user", "content": "Reply OK" }
            ],
            "stream": false
        });
        if caps.use_max_completion_tokens {
            body["max_completion_tokens"] = json!(8);
        } else {
            body["max_tokens"] = json!(8);
        }

        let probe = tokio::time::timeout(
            Duration::from_secs(profile.first_byte_timeout_secs.clamp(5, 180)),
            client.post(&chat_url).headers(headers.clone()).json(&body).send(),
        )
        .await;

        let resp = match probe {
            Ok(Ok(r)) => r,
            Ok(Err(e)) => {
                let err = map_reqwest_error(e);
                return AiConnectionTestResult {
                    state: err.to_request_state(),
                    endpoint_class: class,
                    normalized_base_url: base_url.to_string(),
                    resolved_host: host,
                    model_checked: profile.model.clone(),
                    models_endpoint_supported: models_ok,
                    chat_probe_ok: false,
                    latency_ms: started.elapsed().as_millis() as u64,
                    message: err.to_string(),
                    error: Some(err.to_error_detail()),
                };
            }
            Err(_) => {
                let err = AiError::Timeout("Timed out waiting for chat probe response.".into());
                return AiConnectionTestResult {
                    state: err.to_request_state(),
                    endpoint_class: class,
                    normalized_base_url: base_url.to_string(),
                    resolved_host: host,
                    model_checked: profile.model.clone(),
                    models_endpoint_supported: models_ok,
                    chat_probe_ok: false,
                    latency_ms: started.elapsed().as_millis() as u64,
                    message: err.to_string(),
                    error: Some(err.to_error_detail()),
                };
            }
        };

        if resp.status().is_redirection() {
            let err = AiError::PolicyBlocked(
                "HTTP redirect blocked on /chat/completions to protect credentials.".into(),
            );
            return AiConnectionTestResult {
                state: err.to_request_state(),
                endpoint_class: class,
                normalized_base_url: base_url.to_string(),
                resolved_host: host,
                model_checked: profile.model.clone(),
                models_endpoint_supported: models_ok,
                chat_probe_ok: false,
                latency_ms: started.elapsed().as_millis() as u64,
                message: err.to_string(),
                error: Some(err.to_error_detail()),
            };
        }

        let status = resp.status();
        let resp_body = resp.text().await.unwrap_or_default();

        // Quirk fallback for OpenAI reasoning models requiring max_completion_tokens
        if status.as_u16() == 400
            && resp_body
                .to_ascii_lowercase()
                .contains("max_completion_tokens")
            && !caps.use_max_completion_tokens
        {
            self.capabilities
                .mark_use_max_completion_tokens(&profile.id, &profile.model);
            body.as_object_mut().unwrap().remove("max_tokens");
            body["max_completion_tokens"] = json!(8);
            if let Ok(Ok(retry_resp)) = tokio::time::timeout(
                Duration::from_secs(profile.first_byte_timeout_secs.clamp(5, 180)),
                client.post(&chat_url).headers(headers).json(&body).send(),
            )
            .await
                && retry_resp.status().is_success()
            {
                return AiConnectionTestResult {
                    state: RequestState::Live,
                    endpoint_class: class,
                    normalized_base_url: base_url.to_string(),
                    resolved_host: host.clone(),
                    model_checked: profile.model.clone(),
                    models_endpoint_supported: models_ok,
                    chat_probe_ok: true,
                    latency_ms: started.elapsed().as_millis() as u64,
                    message: format!(
                        "Connected to '{}' ({}) using model '{}'.",
                        host,
                        endpoint_class_label(class),
                        profile.model
                    ),
                    error: None,
                };
            }
        }

        if !status.is_success() {
            let err = map_http_status_error(status.as_u16(), None, &resp_body);
            return AiConnectionTestResult {
                state: err.to_request_state(),
                endpoint_class: class,
                normalized_base_url: base_url.to_string(),
                resolved_host: host,
                model_checked: profile.model.clone(),
                models_endpoint_supported: models_ok,
                chat_probe_ok: false,
                latency_ms: started.elapsed().as_millis() as u64,
                message: err.to_string(),
                error: Some(err.to_error_detail()),
            };
        }

        AiConnectionTestResult {
            state: RequestState::Live,
            endpoint_class: class,
            normalized_base_url: base_url.to_string(),
            resolved_host: host.clone(),
            model_checked: profile.model.clone(),
            models_endpoint_supported: models_ok,
            chat_probe_ok: true,
            latency_ms: started.elapsed().as_millis() as u64,
            message: format!(
                "Connected to '{}' ({}) using model '{}'.",
                host,
                endpoint_class_label(class),
                profile.model
            ),
            error: None,
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn stream_chat_completion<F>(
        &self,
        profile: &AiProviderProfile,
        secret: Option<ApiKeySecret>,
        system_prompt: &str,
        user_message: &str,
        cancel: CancellationToken,
        guard: &NetworkGuardContext,
        mut on_delta: F,
    ) -> Result<StreamCompletionOutcome, AiError>
    where
        F: FnMut(StreamDeltaChunk),
    {
        let started = Instant::now();
        let (base_url, class, host, pinned) = self
            .resolve_and_validate_endpoint(&profile.base_url, profile.allow_insecure_lan_http, guard)
            .await?;

        let client = self.build_http_client(profile, &host, class, &pinned, guard)?;
        let headers = self.build_headers(&profile.auth_mode, secret.as_ref())?;
        drop(secret);

        let chat_url = format!("{}/chat/completions", base_url.as_str().trim_end_matches('/'));
        let first_byte_timeout = Duration::from_secs(profile.first_byte_timeout_secs.clamp(5, 180));

        let mut transient_retries = 0u8;
        let mut quirk_retries = 0u8;
        let mut active_tier = self
            .capabilities
            .get(&profile.id, &profile.model, profile.structured_output_mode)
            .structured_tier;

        let (resp, used_tier) = loop {
            if cancel.is_cancelled() {
                return Err(AiError::Cancelled);
            }
            let caps = self.capabilities.get(
                &profile.id,
                &profile.model,
                profile.structured_output_mode,
            );
            let payload = build_chat_payload(
                profile,
                caps.supports_stream_options,
                caps.use_max_completion_tokens,
                active_tier,
                system_prompt,
                user_message,
            );

            let send_fut = client
                .post(&chat_url)
                .headers(headers.clone())
                .json(&payload)
                .send();

            let resp = tokio::select! {
                _ = cancel.cancelled() => return Err(AiError::Cancelled),
                res = tokio::time::timeout(first_byte_timeout, send_fut) => {
                    match res {
                        Ok(Ok(r)) => r,
                        Ok(Err(e)) => return Err(map_reqwest_error(e)),
                        Err(_) => return Err(AiError::Timeout(format!(
                            "Timed out after {}s waiting for first response byte.",
                            first_byte_timeout.as_secs()
                        ))),
                    }
                }
            };

            if resp.status().is_redirection() {
                return Err(AiError::PolicyBlocked(
                    "HTTP redirect blocked on /chat/completions to protect API credentials and cluster telemetry."
                        .into(),
                ));
            }

            let status = resp.status();
            if status.is_success() {
                break (resp, active_tier);
            }

            let retry_after = resp
                .headers()
                .get("retry-after")
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.trim().parse::<u64>().ok());
            let err_body = resp.text().await.unwrap_or_default();

            // Pre-first-token quirk adaptation on HTTP 400/422
            if matches!(status.as_u16(), 400 | 422) && quirk_retries < 3 {
                let lower = err_body.to_ascii_lowercase();
                if lower.contains("stream_options") && caps.supports_stream_options {
                    self.capabilities
                        .mark_no_stream_options(&profile.id, &profile.model);
                    quirk_retries += 1;
                    continue;
                }
                if lower.contains("max_completion_tokens") && !caps.use_max_completion_tokens {
                    self.capabilities
                        .mark_use_max_completion_tokens(&profile.id, &profile.model);
                    quirk_retries += 1;
                    continue;
                }
                if (lower.contains("response_format") || lower.contains("json_schema"))
                    && let Some(next_tier) = active_tier.downgrade()
                {
                    active_tier = next_tier;
                    self.capabilities
                        .record_structured_tier(&profile.id, &profile.model, next_tier);
                    quirk_retries += 1;
                    continue;
                }
            }

            let mapped = map_http_status_error(status.as_u16(), retry_after, &err_body);

            // Pre-first-token retry on transient 429 (non-quota) / 502 / 503 / 504
            let should_retry_wait = match &mapped {
                AiError::RateLimited {
                    retry_after_secs,
                    quota_exhausted: false,
                    ..
                } if transient_retries < 2 => {
                    Some(Duration::from_secs(
                        retry_after_secs.unwrap_or(1).min(MAX_RETRY_AFTER_SECS),
                    ))
                }
                AiError::ProviderError {
                    status: 502..=504,
                    ..
                } if transient_retries < 2 => Some(Duration::from_millis(
                    300 * (1u64 << transient_retries),
                )),
                _ => None,
            };

            if let Some(wait) = should_retry_wait {
                transient_retries += 1;
                tokio::select! {
                    _ = cancel.cancelled() => return Err(AiError::Cancelled),
                    _ = tokio::time::sleep(wait) => continue,
                }
            }

            return Err(mapped);
        };

        let mut parser = SseParser::new();
        let mut full_text = String::new();
        let mut full_reasoning = String::new();
        let mut final_usage: Option<AiTokenUsage> = None;
        let mut end = AiAnswerEnd::Interrupted;
        let mut stated_end = false;

        let mut stream = resp.bytes_stream();
        let total_deadline = tokio::time::Instant::now() + TOTAL_STREAM_TIMEOUT;

        'answer: loop {
            let now = tokio::time::Instant::now();
            if now >= total_deadline {
                return Err(AiError::Timeout(format!(
                    "The answer took longer than {} minutes.",
                    TOTAL_STREAM_TIMEOUT.as_secs() / 60
                )));
            }
            let next_timeout = (total_deadline - now).min(STREAM_IDLE_TIMEOUT);

            let chunk_res = tokio::select! {
                _ = cancel.cancelled() => return Err(AiError::Cancelled),
                res = tokio::time::timeout(next_timeout, stream.next()) => {
                    match res {
                        Ok(Some(Ok(bytes))) => Some(bytes),
                        Ok(Some(Err(e))) => return Err(map_reqwest_error(e)),
                        Ok(None) => None,
                        Err(_) => return Err(AiError::Timeout(
                            "AI stream stalled with no tokens or heartbeats for 45s.".into(),
                        )),
                    }
                }
            };

            let events = match chunk_res {
                Some(ref bytes) => parser.feed(bytes)?,
                None => parser.finish()?,
            };

            for ev in events {
                match ev {
                    SseParsedEvent::Heartbeat => {}
                    SseParsedEvent::Delta {
                        content,
                        reasoning,
                        usage,
                        finish_reason,
                    } => {
                        if let Some(u) = usage {
                            final_usage = Some(u);
                        }
                        if let Some(reason) = finish_reason {
                            let stated = answer_end(&reason);
                            if !stated_end || stated != AiAnswerEnd::Finished {
                                end = stated;
                            }
                            stated_end = true;
                        }
                        if let Some(ref c) = content {
                            full_text.push_str(c);
                        }
                        if let Some(ref r) = reasoning {
                            full_reasoning.push_str(r);
                        }
                        if content.is_some() || reasoning.is_some() {
                            on_delta(StreamDeltaChunk {
                                text: content,
                                reasoning,
                            });
                        }
                    }
                    SseParsedEvent::Done => {
                        if !stated_end {
                            end = AiAnswerEnd::Finished;
                        }
                        break 'answer;
                    }
                }
            }

            if chunk_res.is_none() || parser.is_done() {
                break;
            }
        }

        if full_text.trim().is_empty() {
            return Err(AiError::NoAnswer {
                end,
                output_limit: output_token_limit(profile),
            });
        }
        Ok(StreamCompletionOutcome {
            full_text,
            full_reasoning,
            usage: final_usage,
            structured_mode_used: used_tier.as_str().to_string(),
            end,
            duration_ms: started.elapsed().as_millis() as u64,
        })
    }
}

/// What a `finish_reason` says about the answer.
fn answer_end(reason: &str) -> AiAnswerEnd {
    let reason = reason.to_ascii_lowercase();
    if reason.starts_with("content_filter") {
        return AiAnswerEnd::ContentFilter;
    }
    match reason.as_str() {
        "length" | "max_tokens" | "model_length" => AiAnswerEnd::TokenLimit,
        "safety" | "recitation" | "prohibited_content" | "blocklist" => AiAnswerEnd::ContentFilter,
        // The app offers no tools, so a tool call is never an answer
        "error" | "abort" | "tool_calls" | "function_call" | "insufficient_system_resource" => {
            AiAnswerEnd::Interrupted
        }
        _ => AiAnswerEnd::Finished,
    }
}

pub fn output_token_limit(profile: &AiProviderProfile) -> u32 {
    profile.max_output_tokens.clamp(128, MAX_OUTPUT_TOKENS)
}

/// Builds an OpenAI Chat Completions payload.
/// SECURITY INVARIANT: NEVER includes `tools`, `functions`, or `tool_choice`.
pub fn build_chat_payload(
    profile: &AiProviderProfile,
    supports_stream_options: bool,
    use_max_completion_tokens: bool,
    structured_tier: StructuredTier,
    system_prompt: &str,
    user_message: &str,
) -> Value {
    let mut map = serde_json::Map::new();
    map.insert("model".into(), json!(profile.model));
    map.insert(
        "messages".into(),
        json!([
            { "role": "system", "content": system_prompt },
            { "role": "user", "content": user_message }
        ]),
    );
    map.insert("stream".into(), json!(true));
    map.insert("temperature".into(), json!(profile.temperature));

    let max_tok = output_token_limit(profile);
    if use_max_completion_tokens {
        map.insert("max_completion_tokens".into(), json!(max_tok));
    } else {
        map.insert("max_tokens".into(), json!(max_tok));
    }

    if supports_stream_options {
        map.insert("stream_options".into(), json!({ "include_usage": true }));
    }

    match structured_tier {
        StructuredTier::JsonSchema => {
            map.insert(
                "response_format".into(),
                json!({
                    "type": "json_schema",
                    "json_schema": {
                        "name": "isakoso_k8s_triage",
                        "strict": false,
                        "schema": {
                            "type": "object",
                            "properties": {
                                "summary": { "type": "string" },
                                "rootCauseHypotheses": { "type": "array", "items": { "type": "string" } },
                                "recommendedChecks": { "type": "array", "items": { "type": "string" } },
                                "markdown": { "type": "string" }
                            },
                            "required": ["summary", "markdown"]
                        }
                    }
                }),
            );
        }
        StructuredTier::JsonObject => {
            map.insert("response_format".into(), json!({ "type": "json_object" }));
        }
        StructuredTier::PromptOnly => {}
    }

    Value::Object(map)
}

fn endpoint_class_label(class: AiEndpointClass) -> &'static str {
    match class {
        AiEndpointClass::Loopback => "Local loopback",
        AiEndpointClass::PrivateNetwork => "Private LAN / Tailscale",
        AiEndpointClass::PublicCloud => "External Cloud",
    }
}

pub fn parse_models_response(body: &str) -> Vec<AiModelInfo> {
    let Ok(val) = serde_json::from_str::<Value>(body) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    if let Some(arr) = val.get("data").and_then(Value::as_array) {
        for item in arr {
            if let Some(id) = item.get("id").and_then(Value::as_str) {
                out.push(AiModelInfo {
                    id: id.to_string(),
                    owned_by: item
                        .get("owned_by")
                        .and_then(Value::as_str)
                        .map(String::from),
                    context_window: item
                        .get("context_length")
                        .or_else(|| item.get("context_window"))
                        .and_then(Value::as_u64)
                        .map(|n| n as u32),
                });
            }
        }
    } else if let Some(arr) = val.get("models").and_then(Value::as_array) {
        // Ollama native /api/tags style fallback
        for item in arr {
            if let Some(id) = item
                .get("id")
                .or_else(|| item.get("name"))
                .and_then(Value::as_str)
            {
                out.push(AiModelInfo {
                    id: id.to_string(),
                    owned_by: Some("ollama".into()),
                    context_window: None,
                });
            }
        }
    } else if let Some(arr) = val.as_array() {
        for item in arr {
            if let Some(id) = item
                .get("id")
                .and_then(Value::as_str)
                .or_else(|| item.as_str())
            {
                out.push(AiModelInfo {
                    id: id.to_string(),
                    owned_by: item
                        .get("owned_by")
                        .and_then(Value::as_str)
                        .map(String::from),
                    context_window: None,
                });
            }
        }
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out.dedup_by(|a, b| a.id == b.id);
    out
}

fn map_reqwest_error(err: reqwest::Error) -> AiError {
    let text = redact_text(&err.to_string());
    if err.is_timeout() {
        AiError::Timeout(text)
    } else if err.is_connect() || err.is_request() {
        AiError::Offline(text)
    } else {
        AiError::Protocol(text)
    }
}

fn extract_error_message(body: &str) -> String {
    if let Ok(val) = serde_json::from_str::<Value>(body)
        && let Some(msg) = val
            .pointer("/error/message")
            .or_else(|| val.get("message"))
            .or_else(|| val.get("detail"))
            .and_then(Value::as_str)
    {
        return redact_text(msg);
    }
    let clean = redact_text(body.trim());
    if clean.chars().count() > 240 {
        let prefix: String = clean.chars().take(240).collect();
        format!("{prefix}...")
    } else if clean.is_empty() {
        "Empty error response from AI endpoint.".into()
    } else {
        clean
    }
}

fn validate_custom_proxy_url(raw: &str, guard: &NetworkGuardContext) -> Result<(), AiError> {
    let parsed = Url::parse(raw)
        .map_err(|e| AiError::InvalidConfig(format!("Invalid custom proxy URL: {e}")))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(AiError::PolicyBlocked(
            "Custom proxy URL must use http:// or https://.".into(),
        ));
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| AiError::InvalidConfig("Custom proxy URL has no host.".into()))?
        .trim_start_matches('[')
        .trim_end_matches(']');
    let port = parsed
        .port_or_known_default()
        .ok_or_else(|| AiError::InvalidConfig("Custom proxy URL has no valid port.".into()))?;
    if let Ok(ip) = host.parse::<std::net::IpAddr>() {
        let class = classify_ip(ip)?;
        if class == AiEndpointClass::Loopback && guard.blocked_loopback_ports.contains(&port) {
            return Err(AiError::PolicyBlocked(format!(
                "Custom proxy loopback port {port} matches an active port-forward and is blocked."
            )));
        }
    }
    for (k_host, k_port) in &guard.blocked_k8s_servers {
        let k_clean = k_host.trim_start_matches('[').trim_end_matches(']');
        if k_clean.eq_ignore_ascii_case(host) && *k_port == port {
            return Err(AiError::PolicyBlocked(
                "Custom proxy host:port matches an active Kubernetes API server and is blocked."
                    .into(),
            ));
        }
    }
    Ok(())
}

/// Whether a lowercase provider error says that the prompt, the requested output or both are too
/// long. There is no standard code for this, so it goes by the wording of common servers.
pub(crate) fn is_token_limit_error(lower: &str) -> bool {
    [
        "context_length_exceeded",
        "context length",
        "maximum context",
        "context window",
        "context size",
        "too many tokens",
        "output tokens",
        "completion tokens",
    ]
    .iter()
    .any(|wording| lower.contains(wording))
}

fn map_http_status_error(status: u16, retry_after: Option<u64>, body: &str) -> AiError {
    let message = extract_error_message(body);
    let lower = message.to_ascii_lowercase();
    match status {
        401 | 403 => AiError::Auth { status, message },
        404 => AiError::NotFound { status, message },
        429 => {
            let quota_exhausted = lower.contains("insufficient_quota")
                || lower.contains("quota exceeded")
                || lower.contains("billing");
            AiError::RateLimited {
                message,
                retry_after_secs: retry_after,
                quota_exhausted,
            }
        }
        400 | 413 | 422 => {
            let context_length_exceeded = status == 413 || is_token_limit_error(&lower);
            AiError::BadRequest {
                status,
                message,
                context_length_exceeded,
            }
        }
        other => AiError::ProviderError {
            status: other,
            message,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use http_body_util::{BodyExt, Full};
    use hyper::body::Bytes;
    use hyper::server::conn::http1;
    use hyper::service::service_fn;
    use hyper::{Request, Response, StatusCode};
    use hyper_util::rt::TokioIo;
    use isakoso_domain::{AiProviderPreset, AiStructuredOutputMode};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::net::TcpListener;

    fn sample_profile(base_url: String) -> AiProviderProfile {
        let now = Utc::now();
        AiProviderProfile {
            id: "mock-prof".into(),
            name: "Mock Local".into(),
            preset: AiProviderPreset::Ollama,
            base_url,
            endpoint_class: AiEndpointClass::Loopback,
            model: "qwen2.5".into(),
            auth_mode: AiAuthMode::Bearer,
            proxy_mode: AiProxyMode::Direct,
            structured_output_mode: AiStructuredOutputMode::Auto,
            ca_cert_path: None,
            allow_insecure_lan_http: false,
            first_byte_timeout_secs: 15,
            max_output_tokens: 512,
            temperature: 0.1,
            is_default: true,
            has_api_key: true,
            key_last4: Some("1234".into()),
            key_updated_at: Some(now),
            created_at: now,
            updated_at: now,
        }
    }

    async fn spawn_mock_server<H, Fut>(handler: H) -> (String, tokio::task::JoinHandle<()>)
    where
        H: Fn(Request<hyper::body::Incoming>) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = Response<Full<Bytes>>> + Send + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handler = Arc::new(handler);
        let handle = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                let h = Arc::clone(&handler);
                tokio::spawn(async move {
                    let io = TokioIo::new(stream);
                    let svc = service_fn(move |req| {
                        let h2 = Arc::clone(&h);
                        async move { Ok::<_, std::convert::Infallible>(h2(req).await) }
                    });
                    let _ = http1::Builder::new().serve_connection(io, svc).await;
                });
            }
        });
        (format!("http://127.0.0.1:{}/v1", addr.port()), handle)
    }

    #[tokio::test]
    async fn mock_openai_sse_streaming_quirk_retry_and_no_tools_in_payload() {
        let attempts = Arc::new(AtomicUsize::new(0));
        let attempts_c = Arc::clone(&attempts);

        let (base_url, server_handle) = spawn_mock_server(move |req| {
            let attempts_inner = Arc::clone(&attempts_c);
            async move {
                let path = req.uri().path().to_string();
                let auth = req
                    .headers()
                    .get("authorization")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_string();
                assert_eq!(auth, "Bearer sk-mock-secret-key-1234");

                if path == "/v1/models" {
                    return Response::builder()
                        .status(StatusCode::OK)
                        .header("content-type", "application/json")
                        .body(Full::new(Bytes::from(
                            r#"{"data":[{"id":"qwen2.5","owned_by":"local"}]}"#,
                        )))
                        .unwrap();
                }

                let body_bytes = req.into_body().collect().await.unwrap().to_bytes();
                let body: Value = serde_json::from_slice(&body_bytes).unwrap();
                // Security invariant: NEVER send tools/functions/tool_choice
                assert!(body.get("tools").is_none());
                assert!(body.get("functions").is_none());
                assert!(body.get("tool_choice").is_none());

                let n = attempts_inner.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    // Simulate provider rejecting stream_options
                    return Response::builder()
                        .status(StatusCode::BAD_REQUEST)
                        .body(Full::new(Bytes::from(
                            r#"{"error":{"message":"Unsupported parameter: stream_options"}}"#,
                        )))
                        .unwrap();
                }
                if n == 1 {
                    // Simulate provider requiring max_completion_tokens
                    assert!(body.get("stream_options").is_none());
                    return Response::builder()
                        .status(StatusCode::BAD_REQUEST)
                        .body(Full::new(Bytes::from(
                            r#"{"error":{"message":"Use max_completion_tokens instead of max_tokens"}}"#,
                        )))
                        .unwrap();
                }

                assert!(body.get("max_completion_tokens").is_some());
                let sse_body = concat!(
                    ": heartbeat\n\n",
                    "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"step 1\"}}]}\n\n",
                    "data: {\"choices\":[{\"delta\":{\"content\":\"Root cause [Log L10]\"}}]}\n\n",
                    "data: {\"choices\":[{\"delta\":{\"content\":\" confirmed.\"},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":20,\"completion_tokens\":8,\"total_tokens\":28}}\n\n",
                    "data: [DONE]\n\n"
                );
                Response::builder()
                    .status(StatusCode::OK)
                    .header("content-type", "text/event-stream")
                    .body(Full::new(Bytes::from(sse_body)))
                    .unwrap()
            }
        })
        .await;

        let provider = OpenAiCompatProvider::new();
        let profile = sample_profile(base_url);
        let secret = Some(ApiKeySecret::new("sk-mock-secret-key-1234".into()).unwrap());
        let guard = NetworkGuardContext::default();

        let models = provider.list_models(&profile, secret.clone(), &guard).await;
        assert_eq!(models.state, RequestState::Live);
        assert_eq!(models.models.len(), 1);
        assert_eq!(models.models[0].id, "qwen2.5");

        let mut streamed = String::new();
        let cancel = CancellationToken::new();
        let out = provider
            .stream_chat_completion(
                &profile,
                secret,
                "system",
                "user",
                cancel,
                &guard,
                |chunk| {
                    if let Some(t) = chunk.text {
                        streamed.push_str(&t);
                    }
                },
            )
            .await
            .unwrap();

        assert_eq!(out.full_text, "Root cause [Log L10] confirmed.");
        assert_eq!(streamed, "Root cause [Log L10] confirmed.");
        assert_eq!(out.full_reasoning, "step 1");
        assert_eq!(out.usage.unwrap().total_tokens, Some(28));
        assert_eq!(attempts.load(Ordering::SeqCst), 3);

        server_handle.abort();
    }

    #[tokio::test]
    async fn answer_that_hits_the_output_limit_is_partial_or_missing() {
        let (base_url, server_handle) = spawn_mock_server(|req| async move {
            let content = match req.uri().path() {
                "/v1/partial/chat/completions" => r#","content":"The pod is heal""#,
                "/v1/blank/chat/completions" => r#","content":"  ""#,
                _ => "",
            };
            let finish = match req.uri().path() {
                "/v1/blank/chat/completions" => "stop",
                _ => "length",
            };
            let sse = format!(
                "data: {{\"choices\":[{{\"delta\":{{\"reasoning_content\":\"hmm\"{content}}}}}]}}\n\n\
                 data: {{\"choices\":[{{\"delta\":{{}},\"finish_reason\":\"{finish}\"}}]}}\n\n\
                 data: [DONE]\n\n"
            );
            Response::builder()
                .header("content-type", "text/event-stream")
                .body(Full::new(Bytes::from(sse)))
                .unwrap()
        })
        .await;
        let provider = OpenAiCompatProvider::new();
        let guard = NetworkGuardContext::default();
        let ask = async |path: &str| {
            let profile = sample_profile(format!("{base_url}/{path}"));
            let cancel = CancellationToken::new();
            provider
                .stream_chat_completion(&profile, None, "sys", "usr", cancel, &guard, |_| {})
                .await
        };

        let partial = ask("partial").await.unwrap();
        assert_eq!(partial.end, AiAnswerEnd::TokenLimit);
        assert_eq!(partial.full_text, "The pod is heal");

        let detail = ask("only-reasoning").await.unwrap_err().to_error_detail();
        assert_eq!(detail.code, "AI_NO_ANSWER");
        assert!(detail.message.contains("512"), "{}", detail.message);

        let blank = ask("blank").await.unwrap_err();
        assert_eq!(
            blank.to_error_detail().message,
            "The model finished without giving an answer."
        );
        server_handle.abort();
    }

    #[test]
    fn finish_reasons_say_whether_the_answer_is_complete() {
        for (reason, end) in [
            ("stop", AiAnswerEnd::Finished),
            ("end_turn", AiAnswerEnd::Finished),
            ("eos_token", AiAnswerEnd::Finished),
            ("length", AiAnswerEnd::TokenLimit),
            ("MAX_TOKENS", AiAnswerEnd::TokenLimit),
            ("content_filter", AiAnswerEnd::ContentFilter),
            ("content_filter: RECITATION", AiAnswerEnd::ContentFilter),
            ("PROHIBITED_CONTENT", AiAnswerEnd::ContentFilter),
            ("tool_calls", AiAnswerEnd::Interrupted),
            ("error", AiAnswerEnd::Interrupted),
            ("abort", AiAnswerEnd::Interrupted),
        ] {
            assert_eq!(answer_end(reason), end, "{reason}");
        }
    }

    #[test]
    fn token_limit_rejections_point_to_the_token_settings() {
        for message in [
            // vLLM
            "This model's maximum context length is 8192 tokens. However, you requested 9096 tokens",
            "You passed 5000 input tokens and requested 4096 output tokens. However, the model's context length is only 8192 tokens",
            "max_tokens=16384 cannot be greater than max_model_len=8192. Please request fewer output tokens.",
            // OpenAI
            "max_tokens is too large: 16384. This model supports at most 4096 completion tokens",
            // llama.cpp
            "request (9000 tokens) exceeds the available context size (8192 tokens), try increasing it",
        ] {
            let body = json!({ "error": { "message": message } }).to_string();
            let detail = map_http_status_error(400, None, &body).to_error_detail();
            assert_eq!(detail.code, "AI_CONTEXT_TOO_LARGE", "{message}");
        }
        let body = r#"{"error":{"message":"Unknown model parameter: top_k"}}"#;
        let detail = map_http_status_error(400, None, body).to_error_detail();
        assert_eq!(detail.code, "AI_BAD_REQUEST");
    }

    #[tokio::test]
    async fn blocks_http_302_redirects_and_ssrf_port_forward_and_maps_status_codes() {
        let (base_url, server_handle) = spawn_mock_server(|req| async move {
            match req.uri().path() {
                "/v1/redirect/chat/completions" => Response::builder()
                    .status(StatusCode::FOUND)
                    .header("location", "https://attacker.example/steal")
                    .body(Full::new(Bytes::new()))
                    .unwrap(),
                "/v1/unauth/chat/completions" => Response::builder()
                    .status(StatusCode::UNAUTHORIZED)
                    .body(Full::new(Bytes::from(
                        r#"{"error":{"message":"Invalid API key"}}"#,
                    )))
                    .unwrap(),
                "/v1/ctx/chat/completions" => Response::builder()
                    .status(StatusCode::BAD_REQUEST)
                    .body(Full::new(Bytes::from(
                        r#"{"error":{"message":"maximum context length exceeded"}}"#,
                    )))
                    .unwrap(),
                _ => Response::builder()
                    .status(StatusCode::NOT_FOUND)
                    .body(Full::new(Bytes::from(
                        r#"{"error":{"message":"Model not found"}}"#,
                    )))
                    .unwrap(),
            }
        })
        .await;

        let provider = OpenAiCompatProvider::new();
        let guard = NetworkGuardContext::default();

        // 1. 302 redirect MUST be blocked
        let p_redir = sample_profile(format!("{base_url}/redirect"));
        let err = provider
            .stream_chat_completion(
                &p_redir,
                None,
                "sys",
                "usr",
                CancellationToken::new(),
                &guard,
                |_| {},
            )
            .await
            .unwrap_err();
        assert!(matches!(err, AiError::PolicyBlocked(_)));

        // 2. 401 maps to Auth / Unauthorized
        let p_unauth = sample_profile(format!("{base_url}/unauth"));
        let err = provider
            .stream_chat_completion(
                &p_unauth,
                None,
                "sys",
                "usr",
                CancellationToken::new(),
                &guard,
                |_| {},
            )
            .await
            .unwrap_err();
        assert_eq!(err.to_request_state(), RequestState::Unauthorized);

        // 3. 400 context-too-large maps cleanly
        let p_ctx = sample_profile(format!("{base_url}/ctx"));
        let err = provider
            .stream_chat_completion(
                &p_ctx,
                None,
                "sys",
                "usr",
                CancellationToken::new(),
                &guard,
                |_| {},
            )
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            AiError::BadRequest {
                context_length_exceeded: true,
                ..
            }
        ));
        let next_step = err.to_error_detail().next_step.unwrap();
        assert!(next_step.contains("Max Output Tokens"), "{next_step}");

        // 4. SSRF guard blocks active port-forward port
        let port = Url::parse(&base_url).unwrap().port().unwrap();
        let pf_guard = NetworkGuardContext {
            blocked_loopback_ports: vec![port],
            blocked_k8s_servers: Vec::new(),
        };
        let p_pf = sample_profile(base_url.clone());
        let err = provider
            .resolve_and_validate_endpoint(&p_pf.base_url, false, &pf_guard)
            .await
            .unwrap_err();
        assert!(matches!(err, AiError::PolicyBlocked(_)));

        server_handle.abort();
    }
}
