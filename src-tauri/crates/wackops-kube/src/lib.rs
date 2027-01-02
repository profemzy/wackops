pub mod access;
pub mod client;
mod dra;
pub mod gitops;
mod gpu;
pub mod gpu_live;
pub mod helm;
mod keda;
pub mod kubeconfig;
mod kueue;
pub mod projection;
mod relations;

use thiserror::Error;
use wackops_diagnostics::redact_text;
use wackops_domain::{ErrorDetail, RequestState};

#[derive(Debug, Error)]
pub enum KubeError {
    #[error("Kubeconfig error: {0}")]
    Kubeconfig(String),
    #[error("Kubernetes API error ({status}): {message}")]
    Api {
        status: u16,
        reason: String,
        message: String,
    },
    #[error("Cluster unreachable: {0}")]
    Offline(String),
    #[error("Request timed out: {0}")]
    Timeout(String),
    #[error("Not found: {0}")]
    NotFound(String),
    #[error("Invalid input: {0}")]
    InvalidInput(String),
    #[error("Conflict: {0}")]
    Conflict(String),
    #[error("Internal client error: {0}")]
    Internal(String),
}

/// Joins an error with its causes. Client errors often name the real problem only in a cause.
fn describe_with_causes(err: &(dyn std::error::Error + 'static)) -> String {
    let mut text = err.to_string();
    let mut cause = err.source();
    while let Some(err) = cause {
        let next = err.to_string();
        if !text.contains(&next) {
            text = format!("{text}: {next}");
        }
        cause = err.source();
    }
    text
}

impl KubeError {
    /// Whether a failed dry-run shows that the cluster does not accept the change itself.
    /// `may_write` tells if the user has the permission to make such changes.
    pub fn rejects_change(&self, may_write: bool) -> bool {
        match self {
            // The API server answers 500 if edited YAML has an unknown field
            Self::Api { message, .. }
                if message.contains("failed to create typed patch object") =>
            {
                true
            }
            // Such a webhook did not look at the change
            Self::Api { message, .. } if message.contains("does not support dry run") => false,
            Self::Api { status, .. } => match status {
                400 | 422 => true,
                403 => may_write,
                _ => false,
            },
            _ => false,
        }
    }

    /// Whether a write that failed this way may still have been carried out.
    pub fn outcome_unknown(&self) -> bool {
        match self {
            Self::Offline(_) | Self::Timeout(_) | Self::Internal(_) => true,
            // A proxy error without a Kubernetes code arrives as status 0.
            Self::Api { status, .. } => !(400..500).contains(status),
            Self::Kubeconfig(_) | Self::NotFound(_) | Self::InvalidInput(_) | Self::Conflict(_) => {
                false
            }
        }
    }

    pub fn from_kube(err: kube::Error) -> Self {
        match err {
            kube::Error::Api(status) => {
                let code = status.code;
                let msg = redact_text(&status.message);
                let reason = status.reason.clone();
                if code == 409 {
                    Self::Conflict(format!("Conflict (409 {reason}): {msg}"))
                } else {
                    Self::Api {
                        status: code,
                        reason,
                        message: msg,
                    }
                }
            }
            kube::Error::HyperError(e) => Self::Offline(redact_text(&e.to_string())),
            kube::Error::Service(e) => {
                let text = redact_text(&describe_with_causes(e.as_ref()));
                let lower = text.to_ascii_lowercase();
                if lower.contains("timeout") || lower.contains("timed out") {
                    Self::Timeout(text)
                } else if lower.contains("dns")
                    || lower.contains("connect")
                    || lower.contains("refused")
                    || lower.contains("unreachable")
                    || lower.contains("reset")
                    || lower.contains("tls")
                    || lower.contains("eof")
                {
                    Self::Offline(text)
                } else {
                    Self::Internal(text)
                }
            }
            kube::Error::Auth(e) => Self::Api {
                status: 401,
                reason: "AuthError".to_string(),
                message: redact_text(&e.to_string()),
            },
            other => {
                let text = redact_text(&other.to_string());
                let lower = text.to_ascii_lowercase();
                if lower.contains("timed out") || lower.contains("timeout") {
                    Self::Timeout(text)
                } else if lower.contains("connection refused")
                    || lower.contains("failed to lookup")
                    || lower.contains("unreachable")
                {
                    Self::Offline(text)
                } else {
                    Self::Internal(text)
                }
            }
        }
    }

    pub fn to_request_state(&self) -> RequestState {
        match self {
            Self::Api {
                status: 401 | 403, ..
            } => RequestState::Unauthorized,
            Self::Api { status: 404, .. } | Self::NotFound(_) => RequestState::NotFound,
            Self::Offline(_) | Self::Timeout(_) => RequestState::Offline,
            Self::Kubeconfig(_)
            | Self::Api { .. }
            | Self::InvalidInput(_)
            | Self::Conflict(_)
            | Self::Internal(_) => RequestState::Error,
        }
    }

    pub fn to_error_detail(&self) -> ErrorDetail {
        match self {
            Self::Api {
                status: 401,
                reason,
                message,
            } => ErrorDetail::new(
                "UNAUTHORIZED",
                format!("Authentication failed (401 {reason}): {message}"),
                Some(401),
                true,
                Some("Refresh your kubeconfig token or exec credential plugin, then retry.".into()),
            ),
            Self::Api {
                status: 403,
                reason,
                message,
            } => ErrorDetail::new(
                "FORBIDDEN",
                format!("RBAC permission denied (403 {reason}): {message}"),
                Some(403),
                false,
                Some("Inspect Access/RBAC to verify your Roles and RoleBindings for this verb and namespace.".into()),
            ),
            Self::Api {
                status: 404,
                reason,
                message,
            } => ErrorDetail::new(
                "NOT_FOUND",
                format!("Resource or API group not found (404 {reason}): {message}"),
                Some(404),
                false,
                Some("The object may have been deleted or the CRD is not installed in this cluster.".into()),
            ),
            Self::Api {
                status,
                reason,
                message,
            } => ErrorDetail::new(
                format!("K8S_HTTP_{status}"),
                format!("Kubernetes API error ({status} {reason}): {message}"),
                Some(*status),
                *status >= 500 || *status == 429 || *status == 410,
                Some("Inspect the API server message and retry if transient.".into()),
            ),
            Self::Offline(msg) => ErrorDetail::new(
                "CLUSTER_OFFLINE",
                format!("Cannot reach Kubernetes API server: {msg}"),
                None,
                true,
                Some("Verify VPN/Tailscale, cluster API endpoint reachability, and kubeconfig server address.".into()),
            ),
            Self::Timeout(msg) => ErrorDetail::new(
                "REQUEST_TIMEOUT",
                format!("Kubernetes API request timed out: {msg}"),
                None,
                true,
                Some("The API server did not respond in time. Retry or check cluster load and network latency.".into()),
            ),
            Self::Conflict(msg) => ErrorDetail::new(
                "CONFLICT_409",
                msg.clone(),
                Some(409),
                true,
                Some("Reload the latest object version, review the updated diff, and apply again.".into()),
            ),
            Self::NotFound(msg) => ErrorDetail::new(
                "NOT_FOUND",
                msg.clone(),
                Some(404),
                false,
                Some("Refresh the current list or scope.".into()),
            ),
            Self::Kubeconfig(msg) => ErrorDetail::new(
                "KUBECONFIG_ERROR",
                msg.clone(),
                None,
                false,
                Some("Select a valid kubeconfig file or verify the KUBECONFIG environment variable.".into()),
            ),
            Self::InvalidInput(msg) => ErrorDetail::new(
                "INVALID_INPUT",
                msg.clone(),
                Some(422),
                false,
                Some("Fix the highlighted validation issue before retrying.".into()),
            ),
            Self::Internal(msg) => ErrorDetail::new(
                "CLIENT_ERROR",
                msg.clone(),
                None,
                true,
                Some("Check Diagnostics for redacted client details and retry.".into()),
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proxy_error_without_a_kubernetes_code_leaves_the_outcome_unknown() {
        let body = r#"{"message": "upstream timed out"}"#;
        let status = serde_json::from_str(body).unwrap();
        let error = KubeError::from_kube(kube::Error::Api(status));
        assert!(error.outcome_unknown(), "{error:?}");
    }

    #[test]
    fn maps_errors_to_truthful_request_states() {
        let forbidden = KubeError::Api {
            status: 403,
            reason: "Forbidden".into(),
            message: "pods is forbidden".into(),
        };
        assert_eq!(forbidden.to_request_state(), RequestState::Unauthorized);

        let offline = KubeError::Offline("connection refused".into());
        assert_eq!(offline.to_request_state(), RequestState::Offline);

        let not_found = KubeError::Api {
            status: 404,
            reason: "NotFound".into(),
            message: "pod not found".into(),
        };
        assert_eq!(not_found.to_request_state(), RequestState::NotFound);
    }
}
