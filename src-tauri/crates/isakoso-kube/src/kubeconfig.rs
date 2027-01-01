use crate::KubeError;
use hyper_util::client::legacy::{Client as HyperClient, connect::HttpConnector};
use hyper_util::rt::TokioExecutor;
use isakoso_domain::{AuthMode, ContextId, ContextInfo, RequestState};
use kube::client::ConfigExt;
use kube::config::{AuthInfo, KubeConfigOptions, Kubeconfig};
use kube::{Client, Config};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tower::{BoxError, ServiceBuilder};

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

#[cfg(not(test))]
const REQUEST_IDLE_TIMEOUT: Duration = Duration::from_secs(15);
#[cfg(test)]
const REQUEST_IDLE_TIMEOUT: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClientUse {
    /// Requests that should answer promptly.
    Requests,
    /// Approved changes. Sent once, because kube's retries could run a change again.
    Writes,
    /// Log follow, exec and port-forward, which can be silent for any length of time.
    Streams,
}

pub async fn build_client_for_context(
    kubeconfig: &Kubeconfig,
    context_name: &str,
    client_use: ClientUse,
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
    if client_use == ClientUse::Streams {
        return build_stream_client(config).map_err(KubeError::from_kube);
    }
    config.read_timeout = Some(REQUEST_IDLE_TIMEOUT);
    // Without this, time a pooled connection sat idle counts against the next request.
    config.reset_reader_on_write = true;
    config.default_retry = client_use != ClientUse::Writes;
    config.write_timeout = Some(Duration::from_secs(15));

    Client::try_from(config).map_err(KubeError::from_kube)
}

/// Like `Client::try_from`, but with TCP keepalive, which kube has no setting for. With no read
/// timeout, it is the only way to notice that the network dropped under a quiet stream.
fn build_stream_client(config: Config) -> Result<Client, kube::Error> {
    if config.proxy_url.is_some() {
        return Client::try_from(config);
    }
    let mut connector = HttpConnector::new();
    connector.enforce_http(false);
    connector.set_connect_timeout(config.connect_timeout);
    connector.set_keepalive(Some(Duration::from_secs(30)));
    connector.set_keepalive_interval(Some(Duration::from_secs(10)));
    connector.set_keepalive_retries(Some(3));
    let https = config.rustls_https_connector_with_connector(connector)?;
    let service = ServiceBuilder::new()
        .layer(config.base_uri_layer())
        .option_layer(config.auth_layer()?)
        .layer(config.extra_headers_layer()?)
        .map_err(BoxError::from)
        .service(HyperClient::builder(TokioExecutor::new()).build(https));
    Ok(Client::new(service, config.default_namespace))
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

    #[tokio::test]
    async fn only_stream_clients_wait_through_silence() {
        use crate::client::{open_pod_log_stream, read_next_log_line};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let _ = socket.read(&mut [0u8; 4096]).await;
                    let head = "HTTP/1.1 200 OK\r\nContent-Length: 13\r\n\r\nfirst\n";
                    let _ = socket.write_all(head.as_bytes()).await;
                    tokio::time::sleep(REQUEST_IDLE_TIMEOUT * 3).await;
                    let _ = socket.write_all(b"second\n").await;
                });
            }
        });
        let kubeconfig = Kubeconfig::from_yaml(&format!(
            "{{apiVersion: v1, kind: Config, current-context: t, \
             clusters: [{{name: t, cluster: {{server: 'http://{addr}'}}}}], \
             contexts: [{{name: t, context: {{cluster: t, user: t}}}}], \
             users: [{{name: t, user: {{}}}}]}}"
        ))
        .unwrap();
        let second_line = async |client_use| {
            let client = build_client_for_context(&kubeconfig, "t", client_use)
                .await
                .unwrap();
            let mut logs = open_pod_log_stream(&client, "ns", "pod", None, false, false, 10)
                .await
                .unwrap();
            let first = read_next_log_line(&mut logs).await.unwrap();
            assert_eq!(first.as_deref(), Some("first"));
            read_next_log_line(&mut logs).await
        };

        let (request, stream) = tokio::join!(
            second_line(ClientUse::Requests),
            second_line(ClientUse::Streams)
        );
        assert!(request.is_err());
        assert_eq!(stream.unwrap().as_deref(), Some("second"));
    }

    #[tokio::test]
    async fn request_without_an_answer_is_reported_as_a_timeout() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _unanswered = listener.accept().await;
            std::future::pending::<()>().await;
        });
        let kubeconfig = Kubeconfig::from_yaml(&format!(
            "{{apiVersion: v1, kind: Config, current-context: t, \
             clusters: [{{name: t, cluster: {{server: 'http://{addr}'}}}}], \
             contexts: [{{name: t, context: {{cluster: t, user: t}}}}], \
             users: [{{name: t, user: {{}}}}]}}"
        ))
        .unwrap();
        let client = build_client_for_context(&kubeconfig, "t", ClientUse::Requests)
            .await
            .unwrap();
        let error = KubeError::from_kube(client.apiserver_version().await.unwrap_err());
        assert!(matches!(error, KubeError::Timeout(_)), "{error:?}");
    }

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
