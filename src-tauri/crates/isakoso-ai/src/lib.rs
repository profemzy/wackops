pub mod capabilities;
pub mod client;
pub mod context;
pub mod credentials;
pub mod sse;

use isakoso_domain::{AiAnswerEnd, AiEndpointClass, AiTokenUsage, ErrorDetail, RequestState};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::OnceLock;
use thiserror::Error;
use url::Url;

static RING_PROVIDER_INIT: OnceLock<()> = OnceLock::new();

/// Installs the `ring` crypto provider for `rustls` once per process.
/// Keeps `aws-lc-rs` and OpenSSL completely out of the dependency graph.
pub fn ensure_rustls_ring_provider() {
    RING_PROVIDER_INIT.get_or_init(|| {
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

const TOO_LARGE_HINT: &str = "Uncheck one or more attachments (such as YAML or logs) in the Context Manifest, or lower Max Output Tokens or Max context tokens in Settings -> AI Assistant.";

#[derive(Debug, Error)]
pub enum AiError {
    #[error("Invalid AI endpoint configuration: {0}")]
    InvalidConfig(String),
    #[error("Endpoint blocked by SSRF or transport policy: {0}")]
    PolicyBlocked(String),
    #[error("Credential store error: {0}")]
    Credential(String),
    #[error("AI authentication failed ({status}): {message}")]
    Auth { status: u16, message: String },
    #[error("AI model or endpoint not found ({status}): {message}")]
    NotFound { status: u16, message: String },
    #[error("AI rate limit or quota exceeded: {message}")]
    RateLimited {
        message: String,
        retry_after_secs: Option<u64>,
        quota_exhausted: bool,
    },
    #[error("AI request rejected ({status}): {message}")]
    BadRequest {
        status: u16,
        message: String,
        context_length_exceeded: bool,
    },
    #[error("AI provider server error ({status}): {message}")]
    ProviderError { status: u16, message: String },
    /// Reported inside a reply that had started as a success, so there is no error status.
    #[error("AI server reported an error while answering: {message}")]
    StreamError {
        message: String,
        context_length_exceeded: bool,
    },
    #[error("AI endpoint unreachable: {0}")]
    Offline(String),
    #[error("AI request timed out: {0}")]
    Timeout(String),
    #[error("AI stream cancelled")]
    Cancelled,
    #[error("AI stream protocol error: {0}")]
    Protocol(String),
    /// The model ended without any answer text.
    #[error("AI model returned no answer")]
    NoAnswer {
        end: AiAnswerEnd,
        output_limit: u32,
        usage: Option<AiTokenUsage>,
    },
}

impl AiError {
    pub fn to_request_state(&self) -> RequestState {
        match self {
            Self::Auth { .. } => RequestState::Unauthorized,
            Self::NotFound { .. } => RequestState::NotFound,
            Self::Offline(_) | Self::Timeout(_) => RequestState::Offline,
            Self::InvalidConfig(_)
            | Self::PolicyBlocked(_)
            | Self::Credential(_)
            | Self::RateLimited { .. }
            | Self::BadRequest { .. }
            | Self::ProviderError { .. }
            | Self::StreamError { .. }
            | Self::Cancelled
            | Self::Protocol(_)
            | Self::NoAnswer { .. } => RequestState::Error,
        }
    }

    /// For anything that is stored: leaves out text from the AI server, because it may repeat the
    /// prompt.
    pub fn stored_message(&self) -> String {
        let (what, status) = match self {
            Self::Auth { status, .. } => ("Authentication failed", *status),
            Self::NotFound { status, .. } => ("Model or endpoint not found", *status),
            Self::RateLimited {
                quota_exhausted, ..
            } => {
                let what = if *quota_exhausted {
                    "The AI quota is used up"
                } else {
                    "The AI server's rate limit was reached"
                };
                (what, 429)
            }
            Self::BadRequest {
                status,
                context_length_exceeded,
                ..
            } => {
                let what = if *context_length_exceeded {
                    "The request was too large for the model"
                } else {
                    "The AI server rejected the request"
                };
                (what, *status)
            }
            Self::StreamError {
                context_length_exceeded: true,
                ..
            } => return "The request was too large for the model.".into(),
            Self::StreamError { .. } => {
                return "The AI server reported an error while answering.".into();
            }
            Self::ProviderError { status, .. } => ("The AI server returned an error", *status),
            other => return other.to_error_detail().message,
        };
        format!("{what} ({status}).")
    }

    pub fn to_error_detail(&self) -> ErrorDetail {
        match self {
            Self::InvalidConfig(msg) => ErrorDetail::new(
                "AI_INVALID_CONFIG",
                msg.clone(),
                Some(422),
                false,
                Some("Check the Base URL, model name, and TLS settings in Settings -> AI Assistant.".into()),
            ),
            Self::PolicyBlocked(msg) => ErrorDetail::new(
                "AI_POLICY_BLOCKED",
                msg.clone(),
                Some(403),
                false,
                Some("Verify the endpoint host, scheme (HTTPS), and per-context AI egress policy.".into()),
            ),
            Self::Credential(msg) => ErrorDetail::new(
                "AI_CREDENTIAL_ERROR",
                msg.clone(),
                None,
                false,
                Some("Re-enter your API key in Settings -> AI Assistant.".into()),
            ),
            Self::Auth { status, message } => ErrorDetail::new(
                "AI_UNAUTHORIZED",
                format!("Authentication failed ({status}): {message}"),
                Some(*status),
                false,
                Some("Verify your API key and authentication header mode in Settings -> AI Assistant.".into()),
            ),
            Self::NotFound { status, message } => ErrorDetail::new(
                "AI_NOT_FOUND",
                format!("Model or endpoint not found ({status}): {message}"),
                Some(*status),
                false,
                Some("Verify the Base URL path (e.g. /v1) and that the configured model ID exists on this endpoint.".into()),
            ),
            Self::RateLimited {
                message,
                retry_after_secs,
                quota_exhausted,
            } => ErrorDetail::new(
                if *quota_exhausted {
                    "AI_QUOTA_EXHAUSTED"
                } else {
                    "AI_RATE_LIMITED"
                },
                message.clone(),
                Some(429),
                !*quota_exhausted,
                Some(if let Some(secs) = retry_after_secs {
                    format!("Wait {secs}s and retry, or switch to a local endpoint profile.")
                } else {
                    "Wait briefly and retry, or check provider rate limits and billing quota.".into()
                }),
            ),
            Self::BadRequest {
                status,
                message,
                context_length_exceeded,
            } => ErrorDetail::new(
                if *context_length_exceeded {
                    "AI_CONTEXT_TOO_LARGE"
                } else {
                    "AI_BAD_REQUEST"
                },
                format!("Provider rejected request ({status}): {message}"),
                Some(*status),
                false,
                Some(if *context_length_exceeded {
                    TOO_LARGE_HINT.into()
                } else {
                    "Check model compatibility and structured output settings for this endpoint.".into()
                }),
            ),
            Self::StreamError {
                message,
                context_length_exceeded: true,
            } => ErrorDetail::new(
                "AI_CONTEXT_TOO_LARGE",
                format!("The request was too large for the model: {message}"),
                None,
                false,
                Some(TOO_LARGE_HINT.into()),
            ),
            Self::StreamError { message, .. } => ErrorDetail::new(
                "AI_STREAM_ERROR",
                format!("The AI server reported an error while answering: {message}"),
                None,
                true,
                Some("Retry shortly. If it keeps happening, check the AI server.".into()),
            ),
            Self::ProviderError { status, message } => ErrorDetail::new(
                format!("AI_HTTP_{status}"),
                format!("AI provider error ({status}): {message}"),
                Some(*status),
                *status >= 500,
                Some("The upstream AI endpoint returned an error. Retry shortly.".into()),
            ),
            Self::Offline(msg) => ErrorDetail::new(
                "AI_OFFLINE",
                format!("Cannot reach AI endpoint: {msg}"),
                None,
                true,
                Some("Confirm the local server (e.g. Ollama/vLLM) or network connection is running and reachable.".into()),
            ),
            Self::Timeout(msg) => ErrorDetail::new(
                "AI_TIMEOUT",
                format!("AI request timed out: {msg}"),
                None,
                true,
                Some("If the model is slow to start, raise the First-Byte Timeout in Settings -> AI Assistant. If its answers run long, lower Max Output Tokens.".into()),
            ),
            Self::Cancelled => ErrorDetail::new(
                "AI_CANCELLED",
                "AI analysis was cancelled.",
                None,
                false,
                None,
            ),
            Self::Protocol(msg) => ErrorDetail::new(
                "AI_PROTOCOL_ERROR",
                format!("Unexpected response format from AI endpoint: {msg}"),
                None,
                true,
                Some("Verify the endpoint implements the OpenAI Chat Completions API.".into()),
            ),
            Self::NoAnswer { end, output_limit, .. } => {
                let (message, next_step) = match end {
                    AiAnswerEnd::TokenLimit => (
                        format!("The model ran out of tokens before giving an answer (the output limit is {output_limit})."),
                        "Reasoning uses tokens too. Raise Max Output Tokens in Settings -> AI Assistant or attach less context, then try again.",
                    ),
                    AiAnswerEnd::ContentFilter => (
                        "The AI provider's content filter blocked the answer.".into(),
                        "Change the question or attach less context, or choose another model in Settings -> AI Assistant.",
                    ),
                    AiAnswerEnd::Interrupted => (
                        "The AI server stopped before giving an answer.".into(),
                        "Try again. If it keeps happening, check the AI server.",
                    ),
                    AiAnswerEnd::Finished => (
                        "The model finished without giving an answer.".into(),
                        "Try again, or choose another model in Settings -> AI Assistant.",
                    ),
                };
                ErrorDetail::new("AI_NO_ANSWER", message, None, true, Some(next_step.into()))
            }
        }
    }
}

/// Normalizes an OpenAI-compatible Base URL:
/// - Accepts only `http` or `https` schemes.
/// - Rejects embedded username/password, query strings, or fragments.
/// - Strips accidental trailing `/chat/completions` or `/models`.
/// - Appends `/v1` only when path is empty or `/`; preserves explicit paths (`/v1`, `/api/v1`, `/v1beta/openai`).
pub fn normalize_base_url(raw: &str) -> Result<Url, AiError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AiError::InvalidConfig("Base URL cannot be empty.".into()));
    }
    let mut url = Url::parse(trimmed)
        .map_err(|e| AiError::InvalidConfig(format!("Invalid Base URL '{trimmed}': {e}")))?;

    match url.scheme() {
        "http" | "https" => {}
        other => {
            return Err(AiError::InvalidConfig(format!(
                "Unsupported URL scheme '{other}'. Only http:// and https:// are allowed."
            )));
        }
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(AiError::InvalidConfig(
            "Base URL must not embed credentials. Store API keys in Windows Credential Manager via the API Key field."
                .into(),
        ));
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err(AiError::InvalidConfig(
            "Base URL must not include query parameters or fragments.".into(),
        ));
    }
    if url.host_str().is_none() {
        return Err(AiError::InvalidConfig("Base URL must include a host.".into()));
    }

    let mut path = url.path().trim_end_matches('/').to_string();
    for suffix in ["/chat/completions", "/models"] {
        if let Some(stripped) = path.strip_suffix(suffix) {
            path = stripped.trim_end_matches('/').to_string();
        }
    }
    if path.is_empty() {
        path = "/v1".to_string();
    }
    url.set_path(&path);
    Ok(url)
}

/// Classifies a canonicalized IP address for transport and egress policy enforcement.
/// Returns `Err` for unconditionally blocked SSRF / IMDS / link-local / multicast / unspecified addresses.
pub fn classify_ip(ip: IpAddr) -> Result<AiEndpointClass, AiError> {
    let canonical = canonicalize_ip(ip);
    match canonical {
        IpAddr::V4(v4) => {
            if is_blocked_v4(v4) {
                return Err(AiError::PolicyBlocked(format!(
                    "Resolved IP {v4} is in a blocked link-local, metadata (IMDS), or non-routable range."
                )));
            }
            if v4.is_loopback() {
                Ok(AiEndpointClass::Loopback)
            } else if is_private_v4(v4) {
                Ok(AiEndpointClass::PrivateNetwork)
            } else {
                Ok(AiEndpointClass::PublicCloud)
            }
        }
        IpAddr::V6(v6) => {
            if is_blocked_v6(v6) {
                return Err(AiError::PolicyBlocked(format!(
                    "Resolved IPv6 {v6} is in a blocked link-local, metadata (IMDS), or non-routable range."
                )));
            }
            if v6.is_loopback() {
                Ok(AiEndpointClass::Loopback)
            } else if is_unique_local_v6(v6) {
                Ok(AiEndpointClass::PrivateNetwork)
            } else {
                Ok(AiEndpointClass::PublicCloud)
            }
        }
    }
}

pub fn canonicalize_ip(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V4(v4) => IpAddr::V4(v4),
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                IpAddr::V4(mapped)
            } else {
                IpAddr::V6(v6)
            }
        }
    }
}

fn is_blocked_v4(v4: Ipv4Addr) -> bool {
    let oct = v4.octets();
    v4.is_unspecified()
        || v4.is_link_local() // 169.254.0.0/16 (AWS/GCP/Azure IMDS)
        || v4.is_broadcast()
        || v4.is_multicast()
        || oct[0] == 0 // 0.0.0.0/8
        || (oct[0] == 100 && oct[1] == 100 && oct[2] == 100 && oct[3] == 200) // Alibaba Cloud IMDS
        || (oct[0] >= 240)
}

fn is_private_v4(v4: Ipv4Addr) -> bool {
    let oct = v4.octets();
    v4.is_private() // 10/8, 172.16/12, 192.168/16
        || (oct[0] == 100 && (64..=127).contains(&oct[1])) // RFC 6598 / Tailscale CGNAT 100.64.0.0/10
}

fn is_blocked_v6(v6: Ipv6Addr) -> bool {
    let segs = v6.segments();
    let is_link_local = (segs[0] & 0xffc0) == 0xfe80;
    let is_ec2_imds = v6 == Ipv6Addr::new(0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x0254);
    v6.is_unspecified() || v6.is_multicast() || is_link_local || is_ec2_imds
}

fn is_unique_local_v6(v6: Ipv6Addr) -> bool {
    (v6.segments()[0] & 0xfe00) == 0xfc00
}

/// Static host-based pre-classification (used for UI preview before DNS resolution;
/// actual runtime connections always enforce post-DNS `classify_ip` across all resolved IPs).
pub fn classify_url_static(url: &Url) -> Result<AiEndpointClass, AiError> {
    let host = url
        .host_str()
        .ok_or_else(|| AiError::InvalidConfig("URL has no host.".into()))?;
    let trimmed = host.trim_start_matches('[').trim_end_matches(']');
    let lower = trimmed.to_ascii_lowercase();
    if lower == "localhost" || lower.ends_with(".localhost") {
        return Ok(AiEndpointClass::Loopback);
    }
    if let Ok(ip) = trimmed.parse::<IpAddr>() {
        return classify_ip(ip);
    }
    if lower.ends_with(".local")
        || lower.ends_with(".lan")
        || lower.ends_with(".internal")
        || lower.ends_with(".ts.net")
        || lower.ends_with(".home.arpa")
        || lower.ends_with(".svc")
        || lower.ends_with(".cluster.local")
        || !lower.contains('.')
    {
        Ok(AiEndpointClass::PrivateNetwork)
    } else {
        Ok(AiEndpointClass::PublicCloud)
    }
}

pub fn enforce_scheme_policy(
    url: &Url,
    class: AiEndpointClass,
    allow_insecure_lan_http: bool,
) -> Result<(), AiError> {
    if url.scheme() == "https" {
        return Ok(());
    }
    match class {
        AiEndpointClass::Loopback => Ok(()),
        AiEndpointClass::PrivateNetwork => {
            if allow_insecure_lan_http {
                Ok(())
            } else {
                Err(AiError::PolicyBlocked(
                    "Plaintext http:// on a private/LAN endpoint requires explicitly enabling 'Allow insecure LAN HTTP' on this profile."
                        .into(),
                ))
            }
        }
        AiEndpointClass::PublicCloud => Err(AiError::PolicyBlocked(
            "Public cloud AI endpoints strictly require https://. Plaintext http:// is blocked."
                .into(),
        )),
    }
}

pub fn is_production_context_name(context_name: &str, cluster_name: &str) -> bool {
    let combined = format!("{context_name} {cluster_name}").to_ascii_lowercase();
    combined
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|tok| matches!(tok, "prod" | "production" | "prd" | "live"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_openai_compatible_base_urls() {
        assert_eq!(
            normalize_base_url("http://127.0.0.1:11434")
                .unwrap()
                .as_str(),
            "http://127.0.0.1:11434/v1"
        );
        assert_eq!(
            normalize_base_url("https://api.openai.com/v1/chat/completions")
                .unwrap()
                .as_str(),
            "https://api.openai.com/v1"
        );
        assert_eq!(
            normalize_base_url("https://openrouter.ai/api/v1")
                .unwrap()
                .as_str(),
            "https://openrouter.ai/api/v1"
        );
        assert_eq!(
            normalize_base_url("https://generativelanguage.googleapis.com/v1beta/openai/")
                .unwrap()
                .as_str(),
            "https://generativelanguage.googleapis.com/v1beta/openai"
        );
        assert!(normalize_base_url("https://user:pass@api.openai.com/v1").is_err());
        assert!(normalize_base_url("https://api.openai.com/v1?foo=bar").is_err());
        assert!(normalize_base_url("file:///etc/passwd").is_err());
    }

    #[test]
    fn classifies_ips_and_blocks_imds_and_mapped_ipv6() {
        assert_eq!(
            classify_ip("127.0.0.1".parse().unwrap()).unwrap(),
            AiEndpointClass::Loopback
        );
        assert_eq!(
            classify_ip("100.88.10.2".parse().unwrap()).unwrap(),
            AiEndpointClass::PrivateNetwork
        );
        assert_eq!(
            classify_ip("192.168.1.50".parse().unwrap()).unwrap(),
            AiEndpointClass::PrivateNetwork
        );
        assert_eq!(
            classify_ip("8.8.8.8".parse().unwrap()).unwrap(),
            AiEndpointClass::PublicCloud
        );
        assert!(classify_ip("169.254.169.254".parse().unwrap()).is_err());
        assert!(classify_ip("::ffff:169.254.169.254".parse().unwrap()).is_err());
        assert!(classify_ip("fd00:ec2::254".parse().unwrap()).is_err());
        assert!(classify_ip("100.100.100.200".parse().unwrap()).is_err());
        assert!(classify_ip("fe80::1".parse().unwrap()).is_err());
    }

    #[test]
    fn enforces_https_for_public_cloud_and_opt_in_for_lan_http() {
        let pub_http = normalize_base_url("http://api.openai.com/v1").unwrap();
        assert!(enforce_scheme_policy(&pub_http, AiEndpointClass::PublicCloud, true).is_err());

        let lan_http = normalize_base_url("http://192.168.1.20:8000/v1").unwrap();
        assert!(enforce_scheme_policy(&lan_http, AiEndpointClass::PrivateNetwork, false).is_err());
        assert!(enforce_scheme_policy(&lan_http, AiEndpointClass::PrivateNetwork, true).is_ok());

        let local_http = normalize_base_url("http://127.0.0.1:11434/v1").unwrap();
        assert!(enforce_scheme_policy(&local_http, AiEndpointClass::Loopback, false).is_ok());
    }
}
