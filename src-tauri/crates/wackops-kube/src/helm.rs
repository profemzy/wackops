use crate::client::diff_json_values;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use flate2::read::GzDecoder;
use k8s_openapi::api::core::v1::Secret;
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeMap;
use std::io::Read;
use wackops_diagnostics::{
    Pseudonymizer, RedactionOptions, redact_json_value_with_stats, redact_text,
};
use wackops_domain::{HelmReleaseSummary, HelmResourceDiff, HelmRevisionDiff};

#[derive(Debug, Deserialize)]
struct HelmReleasePayload {
    name: Option<String>,
    namespace: Option<String>,
    version: Option<i32>,
    info: Option<HelmInfo>,
    chart: Option<HelmChart>,
    config: Option<Value>,
    manifest: Option<String>,
}

#[derive(Debug, Deserialize)]
struct HelmInfo {
    status: Option<String>,
    description: Option<String>,
    last_deployed: Option<String>,
    notes: Option<String>,
}

#[derive(Debug, Deserialize)]
struct HelmChart {
    metadata: Option<HelmChartMeta>,
}

#[derive(Debug, Deserialize)]
struct HelmChartMeta {
    name: Option<String>,
    version: Option<String>,
    #[serde(rename = "appVersion")]
    app_version: Option<String>,
}

/// Decodes a Kubernetes Secret of type `helm.sh/release.v1` into a `HelmReleaseSummary`.
/// Helm v3 stores the release JSON gzipped, then base64-encoded inside the Secret's `data.release` bytes.
pub fn decode_helm_secret(secret: &Secret) -> Result<HelmReleaseSummary, String> {
    let secret_name = secret.metadata.name.as_deref().unwrap_or("unknown");
    let secret_ns = secret
        .metadata
        .namespace
        .clone()
        .unwrap_or_else(|| "default".to_string());

    let data = secret
        .data
        .as_ref()
        .ok_or_else(|| format!("Helm secret '{secret_name}' has no data map"))?;
    let release_bytes = data
        .get("release")
        .ok_or_else(|| format!("Helm secret '{secret_name}' is missing 'release' key"))?;

    decode_helm_release_bytes(&release_bytes.0, &secret_ns, secret_name)
}

pub fn decode_helm_release_bytes(
    raw_secret_value: &[u8],
    fallback_namespace: &str,
    secret_name: &str,
) -> Result<HelmReleaseSummary, String> {
    let trimmed = std::str::from_utf8(raw_secret_value)
        .map_err(|e| format!("Invalid UTF-8 in Helm release '{secret_name}': {e}"))?
        .trim();
    let decoded = STANDARD
        .decode(trimmed)
        .map_err(|e| format!("Helm base64 decode failed for '{secret_name}': {e}"))?;

    let json_bytes = if decoded.len() >= 2 && decoded[0] == 0x1f && decoded[1] == 0x8b {
        let mut decoder = GzDecoder::new(&decoded[..]);
        let mut out = Vec::new();
        decoder
            .read_to_end(&mut out)
            .map_err(|e| format!("Helm gzip decompress failed for '{secret_name}': {e}"))?;
        out
    } else {
        decoded
    };

    let payload: HelmReleasePayload = serde_json::from_slice(&json_bytes)
        .map_err(|e| format!("Helm JSON parse failed for '{secret_name}': {e}"))?;

    let chart_meta = payload.chart.and_then(|c| c.metadata);
    let info = payload.info;
    let opts = RedactionOptions {
        strip_k8s_metadata_bloat: true,
        ..Default::default()
    };
    let mut pseudo = Pseudonymizer::new();
    let safe_values = payload.config.map(|cfg| {
        let redacted = redact_json_value_with_stats(&cfg, &opts, &mut pseudo).sanitized;
        serde_json::to_string_pretty(&redacted).unwrap_or_default()
    });

    Ok(HelmReleaseSummary {
        name: payload.name.unwrap_or_else(|| secret_name.to_string()),
        namespace: payload
            .namespace
            .unwrap_or_else(|| fallback_namespace.to_string()),
        revision: payload.version.unwrap_or(1),
        status: info
            .as_ref()
            .and_then(|i| i.status.clone())
            .unwrap_or_else(|| "unknown".to_string()),
        chart_name: chart_meta
            .as_ref()
            .and_then(|m| m.name.clone())
            .unwrap_or_else(|| "unknown".to_string()),
        chart_version: chart_meta
            .as_ref()
            .and_then(|m| m.version.clone())
            .unwrap_or_else(|| "unknown".to_string()),
        app_version: chart_meta
            .as_ref()
            .and_then(|m| m.app_version.clone())
            .unwrap_or_else(|| "-".to_string()),
        updated_at: info.as_ref().and_then(|i| i.last_deployed.clone()),
        description: info
            .as_ref()
            .and_then(|i| i.description.clone())
            .unwrap_or_default(),
        notes: info.and_then(|i| i.notes).map(|n| redact_text(&n)),
        values_json: safe_values,
        manifest_yaml: payload.manifest.map(|m| redact_helm_manifest(&m)),
    })
}

/// Parses each `---` document on its own, so a malformed one cannot affect the others.
/// The multi-document iterator in `serde_yaml_ng` repeats a syntax error forever.
fn manifest_documents(
    manifest: &str,
) -> impl Iterator<Item = Result<Value, serde_yaml_ng::Error>> + use<> {
    let mut docs = vec![String::new()];
    for line in manifest.split_inclusive('\n') {
        let starts_document = line
            .strip_prefix("---")
            .is_some_and(|rest| rest.is_empty() || rest.starts_with([' ', '\t', '\r', '\n']));
        if starts_document {
            docs.push(String::new());
        }
        if let Some(doc) = docs.last_mut() {
            doc.push_str(line);
        }
    }
    docs.into_iter().map(|doc| serde_yaml_ng::from_str(&doc))
}

/// Structurally parses multi-document Helm manifests via `serde_yaml_ng`.
/// Drops any `Secret` or `SecretList` document (regardless of quoting, spacing, or inline comments),
/// drops `Secret` items nested inside `kind: List`, and runs the strengthened JSON/YAML redactor
/// on all remaining documents.
pub fn redact_helm_manifest(manifest: &str) -> String {
    let opts = RedactionOptions {
        strip_k8s_metadata_bloat: true,
        ..Default::default()
    };
    let mut pseudo = Pseudonymizer::new();
    let mut out_docs: Vec<String> = Vec::new();
    let mut parsed_any = false;

    for doc in manifest_documents(manifest) {
        match doc {
            Ok(Value::Null) => continue,
            Ok(mut val) => {
                parsed_any = true;
                let kind = val
                    .get("kind")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim();
                if kind.eq_ignore_ascii_case("Secret") || kind.eq_ignore_ascii_case("SecretList") {
                    out_docs.push("# [Secret manifest redacted in Helm release preview]".to_string());
                    continue;
                }
                if kind.eq_ignore_ascii_case("List")
                    && let Some(items) = val.get_mut("items").and_then(Value::as_array_mut)
                {
                    let mut secret_dropped = 0usize;
                    items.retain(|item| {
                        let ik = item
                            .get("kind")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .trim();
                        if ik.eq_ignore_ascii_case("Secret")
                            || ik.eq_ignore_ascii_case("SecretList")
                        {
                            secret_dropped += 1;
                            false
                        } else {
                            true
                        }
                    });
                    let redacted = redact_json_value_with_stats(&val, &opts, &mut pseudo).sanitized;
                    let mut rendered =
                        serde_yaml_ng::to_string(&redacted).unwrap_or_else(|_| String::new());
                    if secret_dropped > 0 {
                        rendered = format!(
                            "# [{secret_dropped} Secret item(s) redacted from List]\n{rendered}"
                        );
                    }
                    out_docs.push(rendered.trim().to_string());
                    continue;
                }

                let redacted = redact_json_value_with_stats(&val, &opts, &mut pseudo).sanitized;
                if let Ok(yaml_str) = serde_yaml_ng::to_string(&redacted) {
                    out_docs.push(yaml_str.trim().to_string());
                }
            }
            Err(_) => {
                // Fail-closed fallback on malformed YAML document chunk
                parsed_any = true;
                out_docs.push("# [Unparseable Helm manifest document omitted for safety]".into());
            }
        }
    }

    if !parsed_any && !manifest.trim().is_empty() {
        // Fallback when raw text contains only comments or unparseable fragments
        let has_secret_hint = manifest.to_ascii_lowercase().contains("secret");
        if has_secret_hint {
            return "# [Secret manifest redacted in Helm release preview]".to_string();
        }
        return redact_text(manifest);
    }

    out_docs.join("\n---\n")
}

type ManifestResourceKey = (String, Option<String>, String);

fn parse_manifest_resources(manifest: &str) -> (BTreeMap<ManifestResourceKey, Value>, usize) {
    let mut map = BTreeMap::new();
    let redacted_secret_markers = manifest
        .lines()
        .filter(|l| l.contains("[Secret manifest redacted") || l.contains("Secret item(s) redacted"))
        .count();

    for val in manifest_documents(manifest).flatten() {
        if val.is_null() {
            continue;
        }
        let kind = val
            .get("kind")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        if kind.is_empty()
            || kind.eq_ignore_ascii_case("Secret")
            || kind.eq_ignore_ascii_case("SecretList")
        {
            continue;
        }
        let name = val
            .pointer("/metadata/name")
            .and_then(Value::as_str)
            .unwrap_or("unnamed")
            .to_string();
        let namespace = val
            .pointer("/metadata/namespace")
            .and_then(Value::as_str)
            .map(String::from);
        map.insert((kind, namespace, name), val);
    }

    (map, redacted_secret_markers)
}

/// Computes a deterministic, redacted diff between two Helm revisions of the same release.
pub fn diff_helm_revisions(
    rev_a: &HelmReleaseSummary,
    rev_b: &HelmReleaseSummary,
) -> HelmRevisionDiff {
    let old_vals: Value = rev_a
        .values_json
        .as_deref()
        .and_then(|s| serde_json::from_str(s).ok())
        .unwrap_or_else(|| Value::Object(serde_json::Map::new()));
    let new_vals: Value = rev_b
        .values_json
        .as_deref()
        .and_then(|s| serde_json::from_str(s).ok())
        .unwrap_or_else(|| Value::Object(serde_json::Map::new()));

    let values_diff = diff_json_values("values", &old_vals, &new_vals);

    let (old_res, old_sec) = rev_a
        .manifest_yaml
        .as_deref()
        .map(parse_manifest_resources)
        .unwrap_or_default();
    let (new_res, new_sec) = rev_b
        .manifest_yaml
        .as_deref()
        .map(parse_manifest_resources)
        .unwrap_or_default();

    let mut resource_diffs = Vec::new();
    for (key, old_doc) in &old_res {
        match new_res.get(key) {
            None => {
                resource_diffs.push(HelmResourceDiff {
                    kind: key.0.clone(),
                    namespace: key.1.clone(),
                    name: key.2.clone(),
                    change_type: "removed".to_string(),
                    diff_lines: diff_json_values("", old_doc, &Value::Null),
                });
            }
            Some(new_doc) => {
                let lines = diff_json_values("", old_doc, new_doc);
                if !lines.is_empty() {
                    resource_diffs.push(HelmResourceDiff {
                        kind: key.0.clone(),
                        namespace: key.1.clone(),
                        name: key.2.clone(),
                        change_type: "modified".to_string(),
                        diff_lines: lines,
                    });
                }
            }
        }
    }
    for (key, new_doc) in &new_res {
        if !old_res.contains_key(key) {
            resource_diffs.push(HelmResourceDiff {
                kind: key.0.clone(),
                namespace: key.1.clone(),
                name: key.2.clone(),
                change_type: "added".to_string(),
                diff_lines: diff_json_values("", &Value::Null, new_doc),
            });
        }
    }

    HelmRevisionDiff {
        release_name: rev_b.name.clone(),
        namespace: rev_b.namespace.clone(),
        from_revision: rev_a.revision,
        to_revision: rev_b.revision,
        from_chart_version: rev_a.chart_version.clone(),
        to_chart_version: rev_b.chart_version.clone(),
        from_app_version: rev_a.app_version.clone(),
        to_app_version: rev_b.app_version.clone(),
        values_diff,
        resource_diffs,
        secrets_redacted_count: old_sec.max(new_sec),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::Compression;
    use flate2::write::GzEncoder;
    use k8s_openapi::ByteString;
    use std::io::Write;

    #[test]
    fn decodes_gzipped_helm_v3_release_secret_and_redacts_values() {
        let release_json = serde_json::json!({
            "name": "ingress-nginx",
            "namespace": "ingress",
            "version": 4,
            "info": {
                "status": "deployed",
                "description": "Upgrade complete",
                "last_deployed": "2026-12-30T10:00:00Z",
                "notes": "Ingress controller ready."
            },
            "chart": {
                "metadata": {
                    "name": "ingress-nginx",
                    "version": "4.12.0",
                    "appVersion": "1.12.0"
                }
            },
            "config": {
                "replicaCount": 2,
                "apiPassword": "very-secret-password"
            },
            "manifest": "apiVersion: v1\nkind: Service\nmetadata:\n  name: ingress-nginx"
        });
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder
            .write_all(release_json.to_string().as_bytes())
            .unwrap();
        let gz = encoder.finish().unwrap();
        let helm_b64 = STANDARD.encode(gz);

        let mut data = BTreeMap::new();
        data.insert("release".to_string(), ByteString(helm_b64.into_bytes()));
        let mut secret = Secret::default();
        secret.metadata.name = Some("sh.helm.release.v1.ingress-nginx.v4".into());
        secret.metadata.namespace = Some("ingress".into());
        secret.type_ = Some("helm.sh/release.v1".into());
        secret.data = Some(data);

        let decoded = decode_helm_secret(&secret).unwrap();
        assert_eq!(decoded.name, "ingress-nginx");
        assert_eq!(decoded.namespace, "ingress");
        assert_eq!(decoded.revision, 4);
        assert_eq!(decoded.status, "deployed");
        assert_eq!(decoded.chart_version, "4.12.0");
        assert!(
            !decoded
                .values_json
                .unwrap()
                .contains("very-secret-password")
        );
    }

    #[test]
    fn structurally_redacts_quoted_secret_secretlist_and_nested_list_secrets() {
        let manifest = r#"
apiVersion: v1
kind: "Secret" # inline comment
metadata:
  name: db-pass
data:
  password: c3VwZXItc2VjcmV0LWJhc2U2NA==
---
apiVersion: v1
kind: SecretList
items:
  - apiVersion: v1
    kind: Secret
    metadata:
      name: nested-sec
    data:
      token: c2VjcmV0LXRva2Vu
---
apiVersion: v1
kind: List
items:
  - apiVersion: v1
    kind: Secret
    metadata:
      name: sneaky-in-list
    stringData:
      apiKey: live-secret-xyz
  - apiVersion: v1
    kind: ConfigMap
    metadata:
      name: public-cfg
    data:
      MODE: active
      DB_PASSWORD: raw-cm-password
"#;
        let redacted = redact_helm_manifest(manifest);
        assert!(!redacted.contains("c3VwZXItc2VjcmV0LWJhc2U2NA=="));
        assert!(!redacted.contains("c2VjcmV0LXRva2Vu"));
        assert!(!redacted.contains("live-secret-xyz"));
        assert!(!redacted.contains("raw-cm-password"));
        assert!(redacted.contains("public-cfg"));
        assert!(redacted.contains("MODE: active"));
        assert!(redacted.contains("[Secret manifest redacted"));
        assert!(redacted.contains("Secret item(s) redacted from List"));
    }

    #[test]
    fn one_malformed_document_does_not_hang_or_hide_the_rest() {
        let config_map = |name: &str, mode: &str| {
            format!("kind: ConfigMap\nmetadata:\n  name: {name}\ndata:\n  mode: {mode}\n")
        };
        let manifest = |mode: &str| {
            format!(
                "---\n# Source: chart/empty.yaml\n---\n{}---\nkind: Secret\ndata: [hunter2\n--- # broken above\n{}",
                config_map("first", "slow"),
                config_map("last", mode),
            )
        };

        let shown = redact_helm_manifest(&manifest("slow"));
        assert!(shown.contains("name: first") && shown.contains("name: last"));
        assert_eq!(shown.matches("[Unparseable Helm manifest").count(), 1);
        assert!(!shown.contains("hunter2"));

        // A no-break space does not end a document, so this is still inside the Secret
        let quoted = "kind: Secret\ndata: \"first\n---\u{a0}dsn: hunter2\"\n";
        assert!(!redact_helm_manifest(quoted).contains("hunter2"));

        let (old, _) = parse_manifest_resources(&manifest("slow"));
        let (new, _) = parse_manifest_resources(&manifest("fast"));
        assert_eq!(old.len(), 2);
        assert_ne!(old, new);
    }

    #[test]
    fn diffs_two_helm_revisions_deterministically() {
        let rev1 = HelmReleaseSummary {
            name: "payments".into(),
            namespace: "prod".into(),
            revision: 1,
            status: "superseded".into(),
            chart_name: "payments".into(),
            chart_version: "1.2.0".into(),
            app_version: "1.2.0".into(),
            updated_at: None,
            description: "Install".into(),
            notes: None,
            values_json: Some(r#"{"replicaCount": 2, "image": {"tag": "v1.2.0"}}"#.into()),
            manifest_yaml: Some(
                "apiVersion: apps/v1\nkind: Deployment\nmetadata:\n  name: payments\n  namespace: prod\nspec:\n  replicas: 2\n"
                    .into(),
            ),
        };
        let rev2 = HelmReleaseSummary {
            name: "payments".into(),
            namespace: "prod".into(),
            revision: 2,
            status: "deployed".into(),
            chart_name: "payments".into(),
            chart_version: "1.3.0".into(),
            app_version: "1.3.0".into(),
            updated_at: None,
            description: "Upgrade".into(),
            notes: None,
            values_json: Some(r#"{"replicaCount": 4, "image": {"tag": "v1.3.0"}}"#.into()),
            manifest_yaml: Some(
                "apiVersion: apps/v1\nkind: Deployment\nmetadata:\n  name: payments\n  namespace: prod\nspec:\n  replicas: 4\n"
                    .into(),
            ),
        };
        let diff = diff_helm_revisions(&rev1, &rev2);
        assert_eq!(diff.from_revision, 1);
        assert_eq!(diff.to_revision, 2);
        assert_eq!(diff.values_diff.len(), 2);
        assert_eq!(diff.resource_diffs.len(), 1);
        assert_eq!(diff.resource_diffs[0].change_type, "modified");
        assert!(
            diff.resource_diffs[0]
                .diff_lines
                .iter()
                .any(|l| l.path == "spec.replicas")
        );
    }
}
