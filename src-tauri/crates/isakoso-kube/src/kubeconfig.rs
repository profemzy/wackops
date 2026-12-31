use crate::KubeError;
use isakoso_domain::{AuthMode, ContextId, ContextInfo, RequestState};
use kube::config::{AuthInfo, KubeConfigOptions, Kubeconfig};
use kube::{Client, Config};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Debug, Clone)]
pub struct LoadedKubeconfigs {
    pub sources: Vec<PathBuf>,
    pub merged: Kubeconfig,
    pub contexts: Vec<ContextInfo>,
}

pub fn discover_kubeconfig_paths(extra_paths: &[String]) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    let mut seen = HashSet::new();

    if let Ok(env_val) = std::env::var("KUBECONFIG") {
        let sep = if cfg!(windows) { ';' } else { ':' };
        for segment in env_val.split(sep) {
            let trimmed = segment.trim();
            if !trimmed.is_empty() {
                let pb = PathBuf::from(trimmed);
                if seen.insert(pb.clone()) {
                    paths.push(pb);
                }
            }
        }
    }

    if paths.is_empty()
        && let Some(home) = directories::UserDirs::new().map(|u| u.home_dir().to_path_buf())
    {
        let default_cfg = home.join(".kube").join("config");
        if seen.insert(default_cfg.clone()) {
            paths.push(default_cfg);
        }
    }

    for extra in extra_paths {
        let trimmed = extra.trim();
        if !trimmed.is_empty() {
            let pb = PathBuf::from(trimmed);
            if seen.insert(pb.clone()) {
                paths.push(pb);
            }
        }
    }

    paths
}

pub fn load_kubeconfigs(extra_paths: &[String]) -> Result<LoadedKubeconfigs, KubeError> {
    let candidate_paths = discover_kubeconfig_paths(extra_paths);
    let mut existing_sources = Vec::new();
    let mut merged: Option<Kubeconfig> = None;

    for path in candidate_paths {
        if !path.exists() {
            continue;
        }
        let cfg = Kubeconfig::read_from(&path).map_err(|e| {
            KubeError::Kubeconfig(format!(
                "Failed to parse kubeconfig '{}': {e}",
                path.display()
            ))
        })?;
        existing_sources.push(path);
        merged = Some(match merged {
            None => cfg,
            Some(acc) => acc.merge(cfg).map_err(|e| {
                KubeError::Kubeconfig(format!("Failed to merge kubeconfig files: {e}"))
            })?,
        });
    }

    let merged = merged.ok_or_else(|| {
        KubeError::Kubeconfig(
            "No kubeconfig file found in KUBECONFIG or ~/.kube/config.".to_string(),
        )
    })?;

    let source_display = existing_sources
        .iter()
        .map(|p| p.display().to_string())
        .collect::<Vec<_>>()
        .join("; ");

    let current_name = merged.current_context.clone().unwrap_or_default();
    let mut contexts = Vec::with_capacity(merged.contexts.len());

    for named_ctx in &merged.contexts {
        let ctx_name = named_ctx.name.clone();
        let cluster_name = named_ctx
            .context
            .as_ref()
            .map(|c| c.cluster.clone())
            .unwrap_or_default();
        let default_ns = named_ctx
            .context
            .as_ref()
            .and_then(|c| c.namespace.clone())
            .filter(|ns| !ns.is_empty());
        let user_name = named_ctx
            .context
            .as_ref()
            .and_then(|c| c.user.clone())
            .unwrap_or_default();

        let cluster_entry = merged
            .clusters
            .iter()
            .find(|c| c.name == cluster_name)
            .and_then(|c| c.cluster.as_ref());

        let server = cluster_entry
            .and_then(|c| c.server.clone())
            .unwrap_or_else(|| "unknown".to_string());
        let insecure_tls = cluster_entry
            .and_then(|c| c.insecure_skip_tls_verify)
            .unwrap_or(false);

        let auth_mode = merged
            .auth_infos
            .iter()
            .find(|a| a.name == user_name)
            .and_then(|a| a.auth_info.as_ref())
            .map(classify_auth_mode)
            .unwrap_or(AuthMode::Unknown);

        contexts.push(ContextInfo {
            id: ContextId::new(ctx_name.clone()),
            name: ctx_name.clone(),
            cluster_name,
            server,
            default_namespace: default_ns,
            auth_mode,
            insecure_tls,
            source_path: source_display.clone(),
            is_current: ctx_name == current_name,
            is_demo: false,
            kubernetes_version: None,
            connection_state: RequestState::Idle,
            last_contact_at: None,
            last_error: None,
        });
    }

    Ok(LoadedKubeconfigs {
        sources: existing_sources,
        merged,
        contexts,
    })
}

pub fn load_kubeconfig_from_file(path: &Path) -> Result<LoadedKubeconfigs, KubeError> {
    let extra = vec![path.display().to_string()];
    let cfg = Kubeconfig::read_from(path).map_err(|e| {
        KubeError::Kubeconfig(format!(
            "Failed to parse kubeconfig '{}': {e}",
            path.display()
        ))
    })?;
    let source_display = path.display().to_string();
    let current_name = cfg.current_context.clone().unwrap_or_default();
    let mut contexts = Vec::with_capacity(cfg.contexts.len());
    for named_ctx in &cfg.contexts {
        let ctx_name = named_ctx.name.clone();
        let cluster_name = named_ctx
            .context
            .as_ref()
            .map(|c| c.cluster.clone())
            .unwrap_or_default();
        let default_ns = named_ctx
            .context
            .as_ref()
            .and_then(|c| c.namespace.clone())
            .filter(|ns| !ns.is_empty());
        let user_name = named_ctx
            .context
            .as_ref()
            .and_then(|c| c.user.clone())
            .unwrap_or_default();
        let cluster_entry = cfg
            .clusters
            .iter()
            .find(|c| c.name == cluster_name)
            .and_then(|c| c.cluster.as_ref());
        let server = cluster_entry
            .and_then(|c| c.server.clone())
            .unwrap_or_else(|| "unknown".to_string());
        let insecure_tls = cluster_entry
            .and_then(|c| c.insecure_skip_tls_verify)
            .unwrap_or(false);
        let auth_mode = cfg
            .auth_infos
            .iter()
            .find(|a| a.name == user_name)
            .and_then(|a| a.auth_info.as_ref())
            .map(classify_auth_mode)
            .unwrap_or(AuthMode::Unknown);
        contexts.push(ContextInfo {
            id: ContextId::new(ctx_name.clone()),
            name: ctx_name.clone(),
            cluster_name,
            server,
            default_namespace: default_ns,
            auth_mode,
            insecure_tls,
            source_path: source_display.clone(),
            is_current: ctx_name == current_name,
            is_demo: false,
            kubernetes_version: None,
            connection_state: RequestState::Idle,
            last_contact_at: None,
            last_error: None,
        });
    }
    let _ = extra;
    Ok(LoadedKubeconfigs {
        sources: vec![path.to_path_buf()],
        merged: cfg,
        contexts,
    })
}

pub async fn build_client_for_context(
    kubeconfig: &Kubeconfig,
    context_name: &str,
) -> Result<Client, KubeError> {
    let options = KubeConfigOptions {
        context: Some(context_name.to_string()),
        cluster: None,
        user: None,
    };
    let mut config = Config::from_custom_kubeconfig(kubeconfig.clone(), &options)
        .await
        .map_err(|e| {
            KubeError::Kubeconfig(format!("Context '{context_name}' config error: {e}"))
        })?;

    config.connect_timeout = Some(Duration::from_secs(5));
    config.read_timeout = Some(Duration::from_secs(15));
    config.write_timeout = Some(Duration::from_secs(15));

    Client::try_from(config).map_err(KubeError::from_kube)
}

fn classify_auth_mode(info: &AuthInfo) -> AuthMode {
    if info.exec.is_some() {
        AuthMode::ExecPlugin
    } else if info.client_certificate.is_some() || info.client_certificate_data.is_some() {
        AuthMode::ClientCert
    } else if info.token.is_some() || info.token_file.is_some() {
        AuthMode::BearerToken
    } else if info.auth_provider.is_some() {
        AuthMode::Oidc
    } else if info.username.is_some() || info.password.is_some() {
        AuthMode::Basic
    } else {
        AuthMode::Unknown
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn parses_kubeconfig_without_exposing_tokens() {
        let tmp = std::env::temp_dir().join(format!("isakoso-kc-{}.yaml", uuid::Uuid::new_v4()));
        let yaml = r#"
apiVersion: v1
kind: Config
current-context: prod-a
clusters:
  - name: cluster-a
    cluster:
      server: https://127.0.0.1:6443
      insecure-skip-tls-verify: true
contexts:
  - name: prod-a
    context:
      cluster: cluster-a
      user: user-a
      namespace: payments
users:
  - name: user-a
    user:
      token: super-secret-kube-token-never-expose
"#;
        fs::write(&tmp, yaml).unwrap();
        let loaded = load_kubeconfig_from_file(&tmp).unwrap();
        assert_eq!(loaded.contexts.len(), 1);
        let ctx = &loaded.contexts[0];
        assert_eq!(ctx.name, "prod-a");
        assert_eq!(ctx.auth_mode, AuthMode::BearerToken);
        assert!(ctx.insecure_tls);
        assert_eq!(ctx.default_namespace.as_deref(), Some("payments"));
        let serialized = serde_json::to_string(ctx).unwrap();
        assert!(!serialized.contains("super-secret-kube-token-never-expose"));
        let _ = fs::remove_file(&tmp);
    }
}
