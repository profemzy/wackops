use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use flate2::read::GzDecoder;
use isakoso_diagnostics::{redact_json_value, redact_text};
use isakoso_domain::HelmReleaseSummary;
use k8s_openapi::api::core::v1::Secret;
use serde::Deserialize;
use std::io::Read;

#[derive(Debug, Deserialize)]
struct HelmReleasePayload {
    name: Option<String>,
    namespace: Option<String>,
    version: Option<i32>,
    info: Option<HelmInfo>,
    chart: Option<HelmChart>,
    config: Option<serde_json::Value>,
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
    // Helm v3 driver base64-encodes the gzipped JSON before storing it in Kubernetes Secret data.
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
    let safe_values = payload.config.map(|cfg| {
        let redacted = redact_json_value(&cfg);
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

fn redact_helm_manifest(manifest: &str) -> String {
    let mut out_docs = Vec::new();
    for doc in manifest.split("\n---") {
        let is_secret_doc = doc
            .lines()
            .any(|l| l.trim().eq_ignore_ascii_case("kind: Secret"));
        if is_secret_doc {
            out_docs.push("# [Secret manifest redacted in Helm release preview]".to_string());
        } else {
            out_docs.push(redact_text(doc));
        }
    }
    out_docs.join("\n---")
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::Compression;
    use flate2::write::GzEncoder;
    use k8s_openapi::ByteString;
    use std::collections::BTreeMap;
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
}
