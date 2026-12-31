use chrono::Utc;
use directories::BaseDirs;
use isakoso_domain::DiagnosticsReport;
use regex::Regex;
use serde_json::Value;
use std::collections::VecDeque;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use thiserror::Error;
use zip::ZipWriter;
use zip::write::SimpleFileOptions;

const MAX_IN_MEMORY_LOGS: usize = 500;
const MAX_LOG_FILE_BYTES: u64 = 2 * 1024 * 1024;

#[derive(Debug, Error)]
pub enum DiagnosticsError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("Zip export error: {0}")]
    Zip(#[from] zip::result::ZipError),
    #[error("Serialization error: {0}")]
    Json(#[from] serde_json::Error),
}

static BEARER_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(authorization|proxy-authorization)\s*:\s*[^\r\n]+").unwrap()
});
static TOKEN_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)\b(bearer\s+[A-Za-z0-9._\-~+/]+=*|["']?(?:token|password|passwd|client-key-data|client-certificate-data|api[_-]?key|secret|private[_-]?key)["']?\s*[:=]\s*["']?[^\s,;'"\r\n\}]+["']?)"#)
        .unwrap()
});
static PEM_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?s)-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----.*?-----END [A-Z0-9 ]*PRIVATE KEY-----")
        .unwrap()
});
static URL_CREDS_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"([a-zA-Z][a-zA-Z0-9+.-]*://)([^/\s:@]+):([^/\s@]+)@").unwrap());

pub fn redact_text(input: &str) -> String {
    let step1 = PEM_RE.replace_all(input, "[REDACTED_PRIVATE_KEY]");
    let step2 = BEARER_RE.replace_all(&step1, "$1: [REDACTED]");
    let step3 = URL_CREDS_RE.replace_all(&step2, "$1[REDACTED_USER]:[REDACTED_PASS]@");
    let step4 = TOKEN_RE.replace_all(&step3, "[REDACTED_CREDENTIAL]");
    step4.into_owned()
}

pub fn redact_json_value(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let is_secret_kind = map
                .get("kind")
                .and_then(|v| v.as_str())
                .is_some_and(|k| k.eq_ignore_ascii_case("Secret"));
            let mut out = serde_json::Map::with_capacity(map.len());
            for (k, v) in map {
                let lower = k.to_ascii_lowercase();
                if (is_secret_kind
                    && (lower == "data"
                        || lower == "stringdata"
                        || lower == "kubectl.kubernetes.io/last-applied-configuration"))
                    || lower.contains("token")
                    || lower.contains("password")
                    || lower.contains("passwd")
                    || lower.contains("secret")
                    || lower.contains("private_key")
                    || lower.contains("privatekey")
                    || lower.contains("apikey")
                    || lower.contains("api_key")
                    || lower.contains("authorization")
                    || lower.contains("client-key")
                    || lower.contains("client-certificate")
                {
                    if let Value::Object(secret_map) = v {
                        let mut masked = serde_json::Map::new();
                        for (sk, _) in secret_map {
                            masked.insert(sk.clone(), Value::String("[REDACTED]".to_string()));
                        }
                        out.insert(k.clone(), Value::Object(masked));
                    } else {
                        out.insert(k.clone(), Value::String("[REDACTED]".to_string()));
                    }
                } else {
                    out.insert(k.clone(), redact_json_value(v));
                }
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(redact_json_value).collect()),
        Value::String(s) => Value::String(redact_text(s)),
        other => other.clone(),
    }
}

#[derive(Debug, Clone)]
pub struct AppPaths {
    pub data_dir: PathBuf,
    pub cache_dir: PathBuf,
    pub log_dir: PathBuf,
}

impl AppPaths {
    pub fn resolve() -> Self {
        if let Some(base) = BaseDirs::new() {
            let data_dir = base.config_dir().join("Isakoso");
            let local = base.data_local_dir().join("Isakoso");
            let cache_dir = local.join("cache");
            let log_dir = local.join("logs");
            Self {
                data_dir,
                cache_dir,
                log_dir,
            }
        } else {
            let fallback = std::env::temp_dir().join("Isakoso");
            Self {
                data_dir: fallback.join("data"),
                cache_dir: fallback.join("cache"),
                log_dir: fallback.join("logs"),
            }
        }
    }

    pub fn from_root(root: &Path) -> Self {
        Self {
            data_dir: root.join("roaming"),
            cache_dir: root.join("local").join("cache"),
            log_dir: root.join("local").join("logs"),
        }
    }

    pub fn ensure_dirs(&self) -> Result<(), DiagnosticsError> {
        fs::create_dir_all(&self.data_dir)?;
        fs::create_dir_all(&self.cache_dir)?;
        fs::create_dir_all(&self.log_dir)?;
        Ok(())
    }
}

pub struct DiagnosticsStore {
    paths: AppPaths,
    recent: Mutex<VecDeque<String>>,
}

impl DiagnosticsStore {
    pub fn new(paths: AppPaths) -> Self {
        let _ = paths.ensure_dirs();
        Self {
            paths,
            recent: Mutex::new(VecDeque::with_capacity(MAX_IN_MEMORY_LOGS)),
        }
    }

    pub fn paths(&self) -> &AppPaths {
        &self.paths
    }

    pub fn record(&self, level: &str, component: &str, message: &str) {
        let safe_msg = redact_text(message);
        let line = format!(
            "{} [{}] [{}] {}",
            Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            level,
            component,
            safe_msg
        );

        if let Ok(mut guard) = self.recent.lock() {
            if guard.len() >= MAX_IN_MEMORY_LOGS {
                guard.pop_front();
            }
            guard.push_back(line.clone());

            let log_file = self.paths.log_dir.join("isakoso.log");
            if let Ok(meta) = fs::metadata(&log_file)
                && meta.len() > MAX_LOG_FILE_BYTES
            {
                let rotated = self.paths.log_dir.join("isakoso.log.1");
                let _ = fs::rename(&log_file, rotated);
            }

            if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&log_file) {
                let _ = writeln!(f, "{line}");
            }
        }
    }

    pub fn recent_logs(&self) -> Vec<String> {
        self.recent
            .lock()
            .map(|g| g.iter().cloned().collect())
            .unwrap_or_default()
    }

    pub fn build_report(
        &self,
        app_version: &str,
        kubeconfig_sources: Vec<String>,
        active_contexts: usize,
    ) -> DiagnosticsReport {
        DiagnosticsReport {
            app_name: "Ìṣàkóso - Management / Operations".to_string(),
            app_version: app_version.to_string(),
            os_info: format!("{} {}", std::env::consts::OS, std::env::consts::ARCH),
            kubectl_dependency_required: false,
            kubeconfig_sources: kubeconfig_sources
                .into_iter()
                .map(|p| redact_text(&p))
                .collect(),
            active_contexts,
            log_dir: self.paths.log_dir.display().to_string(),
            data_dir: self.paths.data_dir.display().to_string(),
            recent_logs: self.recent_logs(),
        }
    }

    pub fn export_zip(
        &self,
        target_path: &Path,
        report: &DiagnosticsReport,
    ) -> Result<PathBuf, DiagnosticsError> {
        if let Some(parent) = target_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let file = File::create(target_path)?;
        let mut zip = ZipWriter::new(file);
        let options =
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);

        let report_json = serde_json::to_string_pretty(report)?;
        let safe_report = redact_text(&report_json);
        zip.start_file("diagnostics-report.json", options)?;
        zip.write_all(safe_report.as_bytes())?;

        let logs_joined = self.recent_logs().join("\n");
        let safe_logs = redact_text(&logs_joined);
        zip.start_file("logs/recent.log", options)?;
        zip.write_all(safe_logs.as_bytes())?;

        zip.finish()?;
        Ok(target_path.to_path_buf())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn redacts_tokens_headers_keys_and_urls() {
        let input = "Authorization: Bearer eyJhbGciOiJIUzI1NiJ9.abc.def\n\
                     postgres://admin:supersecret@db.internal:5432/app\n\
                     -----BEGIN RSA PRIVATE KEY-----\nMIIEowIBAAKCAQEA\n-----END RSA PRIVATE KEY-----\n\
                     client-key-data: LS0tLS1CRUdJTiA=\n\
                     {\"token\": \"json-secret-tok\", \"password\": \"json-pass-999\"}";
        let redacted = redact_text(input);
        assert!(!redacted.contains("eyJhbGciOiJIUzI1NiJ9"));
        assert!(!redacted.contains("supersecret"));
        assert!(!redacted.contains("MIIEowIBAAKCAQEA"));
        assert!(!redacted.contains("LS0tLS1CRUdJTiA"));
        assert!(!redacted.contains("json-secret-tok"));
        assert!(!redacted.contains("json-pass-999"));
        assert!(redacted.contains("[REDACTED_PRIVATE_KEY]"));
        assert!(redacted.contains("[REDACTED_PASS]"));
    }

    #[test]
    fn redacts_kubernetes_secret_payloads() {
        let payload = json!({
            "kind": "Secret",
            "metadata": { "name": "db-creds" },
            "data": { "password": "c2VjcmV0MTIz", "apiKey": "a2V5NDU2" }
        });
        let safe = redact_json_value(&payload);
        assert_eq!(safe["data"]["password"], "[REDACTED]");
        assert_eq!(safe["data"]["apiKey"], "[REDACTED]");
        assert_eq!(safe["metadata"]["name"], "db-creds");
    }

    #[test]
    fn exports_redacted_diagnostics_zip() {
        let tmp = std::env::temp_dir().join(format!("isakoso-diag-{}", uuid::Uuid::new_v4()));
        let paths = AppPaths::from_root(&tmp);
        let store = DiagnosticsStore::new(paths);
        store.record(
            "INFO",
            "kube",
            "Connected with Authorization: Bearer secret-tok-123",
        );
        let report = store.build_report("0.1.0", vec!["~/.kube/config".into()], 2);
        let zip_path = tmp.join("bundle.zip");
        store.export_zip(&zip_path, &report).unwrap();
        assert!(zip_path.exists());
        let logs = store.recent_logs().join("\n");
        assert!(!logs.contains("secret-tok-123"));
        let _ = fs::remove_dir_all(&tmp);
    }
}
