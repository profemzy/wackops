//! Live readings from the NVIDIA DCGM exporter on each GPU node, through the Kubernetes API.

use crate::KubeError;
use futures::AsyncReadExt;
use k8s_openapi::api::core::v1::Pod;
use kube::api::ListParams;
use kube::{Api, Client};
use std::collections::BTreeMap;
use std::time::Duration;
use wackops_domain::GpuReading;

const READ_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_BYTES: u64 = 2 * 1024 * 1024;
const DEFAULT_PORT: i32 = 9400;
const MIB: f64 = 1024.0 * 1024.0;

/// Labels that the GPU Operator, NVIDIA's Helm chart and GKE put on their exporter Pods.
const EXPORTER_LABELS: [&str; 2] = [
    "app=nvidia-dcgm-exporter",
    "app.kubernetes.io/name in (dcgm-exporter, gke-managed-dcgm-exporter)",
];

#[derive(Debug, Clone, PartialEq)]
pub struct GpuExporter {
    pub namespace: String,
    pub pod: String,
    pub node: String,
    pub port: i32,
    /// Without this, a request to a dead node would wait until it times out.
    pub ready: bool,
}

/// One exporter for each node. A Service would answer for only one of them.
pub async fn list_gpu_exporters(client: &Client) -> Result<Vec<GpuExporter>, KubeError> {
    let api: Api<Pod> = Api::all(client.clone());
    let params = EXPORTER_LABELS.map(|labels| ListParams::default().labels(labels));
    let (operator, chart) = tokio::try_join!(api.list(&params[0]), api.list(&params[1]))
        .map_err(KubeError::from_kube)?;
    let mut by_node: BTreeMap<String, GpuExporter> = BTreeMap::new();
    for exporter in operator.into_iter().chain(chart).filter_map(exporter) {
        let known = by_node.get(&exporter.node);
        if known.is_none_or(|known| !known.ready && exporter.ready) {
            by_node.insert(exporter.node.clone(), exporter);
        }
    }
    Ok(by_node.into_values().collect())
}

fn exporter(pod: Pod) -> Option<GpuExporter> {
    let spec = pod.spec?;
    let container = spec
        .containers
        .iter()
        .find(|c| c.image.as_deref().is_some_and(|i| i.contains("dcgm")))
        .or(spec.containers.first())?;
    let ports = container.ports.as_deref().unwrap_or_default();
    let port = ports
        .iter()
        .find(|p| p.name.as_deref().is_some_and(|n| n.contains("metrics")))
        .or(ports.first())
        .map_or(DEFAULT_PORT, |p| p.container_port);
    let conditions = pod.status.and_then(|s| s.conditions).unwrap_or_default();
    Some(GpuExporter {
        namespace: pod.metadata.namespace?,
        pod: pod.metadata.name?,
        node: spec.node_name?,
        port,
        ready: pod.metadata.deletion_timestamp.is_none()
            && conditions
                .iter()
                .any(|c| c.type_ == "Ready" && c.status == "True"),
    })
}

pub async fn read_gpu_exporter(
    client: &Client,
    exporter: &GpuExporter,
) -> Result<Vec<GpuReading>, KubeError> {
    let GpuExporter {
        namespace,
        pod,
        port,
        ..
    } = exporter;
    let request = http::Request::get(format!(
        "/api/v1/namespaces/{namespace}/pods/{pod}:{port}/proxy/metrics"
    ))
    .body(Vec::new())
    .map_err(|e| KubeError::InvalidInput(e.to_string()))?;
    let read = async {
        let body = client
            .request_stream(request)
            .await
            .map_err(KubeError::from_kube)?;
        let mut raw = Vec::new();
        std::pin::pin!(body)
            .take(MAX_BYTES + 1)
            .read_to_end(&mut raw)
            .await
            .map_err(|e| KubeError::Offline(e.to_string()))?;
        Ok(raw)
    };
    let raw = tokio::time::timeout(READ_TIMEOUT, read)
        .await
        .map_err(|_| KubeError::Timeout("the GPU exporter did not answer in 5 seconds".into()))??;
    if raw.len() as u64 > MAX_BYTES {
        return Err(KubeError::Internal(
            "the GPU exporter sent more than 2 MiB".into(),
        ));
    }
    let readings = parse_gpu_metrics(&String::from_utf8_lossy(&raw));
    if readings.is_empty() {
        return Err(KubeError::NotFound(
            "the GPU exporter answered without any GPU".into(),
        ));
    }
    Ok(readings)
}

/// The values of one GPU while its lines are read, in MiB, percent, degrees and watts.
#[derive(Default)]
struct Values {
    name: String,
    used: Option<f64>,
    free: Option<f64>,
    reserved: Option<f64>,
    total: Option<f64>,
    load: Option<f64>,
    engine_load: Option<f64>,
    temperature: Option<f64>,
    power: Option<f64>,
    repair_failed: bool,
    last_error: Option<f64>,
    pods: Vec<String>,
}

/// Knows the metric names from before and after DCGM 4.7, which also changed their units.
pub fn parse_gpu_metrics(text: &str) -> Vec<GpuReading> {
    let mut gpus: Vec<(String, Values)> = Vec::new();
    for (metric, labels, value) in text.lines().filter_map(parse_line) {
        let label = |name: &str| {
            let found = labels.iter().find(|(key, _)| key == name);
            found.map(|(_, v)| v.as_str()).filter(|v| !v.is_empty())
        };
        let Some(index) = label("gpu") else { continue };
        let partition = label("GPU_I_ID");
        let id = format!(
            "{}/{}",
            label("UUID").unwrap_or(index),
            partition.unwrap_or_default()
        );
        let at = gpus
            .iter()
            .position(|(known, _)| *known == id)
            .unwrap_or_else(|| {
                let name = match (partition, label("GPU_I_PROFILE")) {
                    (None, _) => format!("GPU {index}"),
                    (Some(_), Some(profile)) => format!("GPU {index}, {profile}"),
                    (Some(partition), None) => format!("GPU {index}, partition {partition}"),
                };
                gpus.push((
                    id,
                    Values {
                        name,
                        ..Default::default()
                    },
                ));
                gpus.len() - 1
            });
        let gpu = &mut gpus[at].1;
        // A shared GPU has a line for each Pod, and some of them count only that Pod
        let keep = |slot: &mut Option<f64>, value: f64, max: f64| {
            if (0.0..=max).contains(&value) {
                *slot = Some(slot.map_or(value, |known| known.max(value)));
            }
        };
        const MAX_MIB: f64 = 16.0 * 1024.0 * 1024.0;
        match metric {
            "DCGM_FI_DEV_FB_USED" => keep(&mut gpu.used, value, MAX_MIB),
            "DCGM_FI_DEV_FB_USED_BYTES" => keep(&mut gpu.used, value / MIB, MAX_MIB),
            "DCGM_FI_DEV_FB_FREE" => keep(&mut gpu.free, value, MAX_MIB),
            "DCGM_FI_DEV_FB_FREE_BYTES" => keep(&mut gpu.free, value / MIB, MAX_MIB),
            "DCGM_FI_DEV_FB_RESERVED" => keep(&mut gpu.reserved, value, MAX_MIB),
            "DCGM_FI_DEV_FB_RESERVED_BYTES" => keep(&mut gpu.reserved, value / MIB, MAX_MIB),
            "DCGM_FI_DEV_FB_TOTAL" => keep(&mut gpu.total, value, MAX_MIB),
            "DCGM_FI_DEV_FB_CAPACITY_BYTES" => keep(&mut gpu.total, value / MIB, MAX_MIB),
            "DCGM_FI_DEV_GPU_UTIL" => keep(&mut gpu.load, value, 100.0),
            "DCGM_FI_DEV_GPU_UTIL_RATIO" => keep(&mut gpu.load, value * 100.0, 100.0),
            "DCGM_FI_PROF_GR_ENGINE_ACTIVE" | "DCGM_FI_PROF_GR_ENGINE_UTIL_RATIO" => {
                keep(&mut gpu.engine_load, value * 100.0, 100.0);
            }
            "DCGM_FI_DEV_GPU_TEMP" | "DCGM_FI_DEV_GPU_TEMP_CELSIUS" => {
                keep(&mut gpu.temperature, value, 200.0);
            }
            "DCGM_FI_DEV_POWER_USAGE" | "DCGM_FI_DEV_BOARD_POWER_WATTS" => {
                keep(&mut gpu.power, value, 10_000.0);
            }
            "DCGM_FI_DEV_ROW_REMAP_FAILURE" | "DCGM_FI_DEV_ROW_REMAP_FAILED" => {
                gpu.repair_failed |= value == 1.0;
            }
            "DCGM_FI_DEV_XID_ERRORS" | "DCGM_FI_DEV_XID_ERROR" if value > 0.0 => {
                keep(&mut gpu.last_error, value, 10_000.0);
            }
            _ => {}
        }
        let pod = label("pod").or(label("pod_name"));
        let namespace = label("namespace").or(label("pod_namespace"));
        if let (Some(pod), Some(namespace)) = (pod, namespace) {
            let pod = format!("{namespace}/{pod}");
            if !gpu.pods.contains(&pod) {
                gpu.pods.push(pod);
            }
        }
    }
    let whole = |value: f64| value.round() as i64;
    gpus.into_iter()
        .map(|(id, gpu)| GpuReading {
            id,
            name: gpu.name,
            memory_used_mib: gpu.used.map(whole),
            memory_total_mib: gpu
                .total
                .or_else(|| Some(gpu.used? + gpu.free? + gpu.reserved.unwrap_or_default()))
                .map(whole),
            load_percent: gpu.load.or(gpu.engine_load).map(whole),
            temperature_celsius: gpu.temperature.map(whole),
            power_watts: gpu.power.map(whole),
            repair_failed: gpu.repair_failed,
            last_error_code: gpu.last_error.map(whole),
            pods: gpu.pods,
        })
        .collect()
}

type Labels = Vec<(String, String)>;

/// `name{label="value",...} 1.5`, with an optional time after the value.
fn parse_line(line: &str) -> Option<(&str, Labels, f64)> {
    if !line.starts_with("DCGM_FI_") {
        return None;
    }
    let (metric, rest) = line.split_once('{')?;
    let mut labels = Vec::new();
    let mut chars = rest.chars();
    loop {
        let key: String = chars.by_ref().take_while(|c| *c != '=').collect();
        if chars.next()? != '"' {
            return None;
        }
        let mut value = String::new();
        loop {
            match chars.next()? {
                '"' => break,
                '\\' => match chars.next()? {
                    'n' => value.push('\n'),
                    escaped => value.push(escaped),
                },
                c => value.push(c),
            }
        }
        labels.push((key.trim().to_string(), value));
        match chars.next()? {
            ',' if chars.as_str().starts_with('}') => {
                chars.next();
                break;
            }
            ',' => {}
            '}' => break,
            _ => return None,
        }
    }
    let value = chars.as_str().split_whitespace().next()?.parse().ok()?;
    Some((metric, labels, value))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gpu(name: &str) -> GpuReading {
        GpuReading {
            id: String::new(),
            name: name.into(),
            memory_used_mib: None,
            memory_total_mib: None,
            load_percent: None,
            temperature_celsius: None,
            power_watts: None,
            repair_failed: false,
            last_error_code: None,
            pods: Vec::new(),
        }
    }

    fn parse(text: &str) -> Vec<GpuReading> {
        let mut found = parse_gpu_metrics(text);
        for reading in &mut found {
            reading.id = String::new();
        }
        found
    }

    #[test]
    fn reads_the_metric_names_since_dcgm_4_7() {
        let labels = r#"gpu="0",UUID="GPU-a",modelName="NVIDIA GeForce RTX 4090",container="main",namespace="ai",pod="chat-0""#;
        let text = format!(
            "# HELP DCGM_FI_DEV_FB_USED_BYTES Used memory\n\
             # TYPE DCGM_FI_DEV_FB_USED_BYTES gauge\n\
             DCGM_FI_DEV_FB_USED_BYTES{{{labels}}} 2.489647104e+10\n\
             DCGM_FI_DEV_FB_CAPACITY_BYTES{{{labels}}} 2.5757220864e+10\n\
             DCGM_FI_DEV_GPU_UTIL_RATIO{{{labels}}} 0.97\n\
             DCGM_FI_DEV_GPU_TEMP_CELSIUS{{{labels}}} 61\n\
             DCGM_FI_DEV_BOARD_POWER_WATTS{{{labels}}} 319.124 1767225600000\n\
             DCGM_FI_DEV_ROW_REMAP_FAILED{{{labels}}} 1\n\
             DCGM_FI_DEV_XID_ERROR{{{labels}}} 31\n"
        );
        assert_eq!(
            parse(&text),
            [GpuReading {
                memory_used_mib: Some(23743),
                memory_total_mib: Some(24564),
                load_percent: Some(97),
                temperature_celsius: Some(61),
                power_watts: Some(319),
                repair_failed: true,
                last_error_code: Some(31),
                pods: vec!["ai/chat-0".into()],
                ..gpu("GPU 0")
            }]
        );
    }

    #[test]
    fn reads_the_older_metric_names() {
        let text = r#"
DCGM_FI_DEV_FB_USED{gpu="1",UUID="GPU-b",pod_name="train-0",pod_namespace="ml"} 1000
DCGM_FI_DEV_FB_FREE{gpu="1",UUID="GPU-b"} 7000
DCGM_FI_DEV_FB_RESERVED{gpu="1",UUID="GPU-b"} 192
DCGM_FI_DEV_GPU_UTIL{gpu="1",UUID="GPU-b"} 45
DCGM_FI_DEV_GPU_TEMP{gpu="1",UUID="GPU-b"} 40
DCGM_FI_DEV_POWER_USAGE{gpu="1",UUID="GPU-b"} 88.6
DCGM_FI_DEV_ROW_REMAP_FAILURE{gpu="1",UUID="GPU-b"} 0
DCGM_FI_DEV_XID_ERRORS{gpu="1",UUID="GPU-b"} 0
"#;
        assert_eq!(
            parse(text),
            [GpuReading {
                memory_used_mib: Some(1000),
                memory_total_mib: Some(8192),
                load_percent: Some(45),
                temperature_celsius: Some(40),
                power_watts: Some(89),
                pods: vec!["ml/train-0".into()],
                ..gpu("GPU 1")
            }]
        );
    }

    #[test]
    fn keeps_shared_gpus_and_partitions_apart() {
        let text = r#"
DCGM_FI_DEV_FB_USED{gpu="0",UUID="GPU-a",namespace="ai",pod="one"} 300
DCGM_FI_DEV_FB_USED{gpu="0",UUID="GPU-a",namespace="ai",pod="two"} 900
DCGM_FI_DEV_FB_USED{gpu="1",UUID="GPU-b",GPU_I_PROFILE="1g.10gb",GPU_I_ID="7"} 10
DCGM_FI_DEV_FB_USED{gpu="1",UUID="GPU-b",GPU_I_PROFILE="1g.10gb",GPU_I_ID="8"} 20
DCGM_FI_PROF_GR_ENGINE_ACTIVE{gpu="1",UUID="GPU-b",GPU_I_PROFILE="1g.10gb",GPU_I_ID="8"} 0.5
"#;
        let used = |name: &str, mib| GpuReading {
            memory_used_mib: Some(mib),
            ..gpu(name)
        };
        assert_eq!(
            parse(text),
            [
                GpuReading {
                    pods: vec!["ai/one".into(), "ai/two".into()],
                    ..used("GPU 0", 900)
                },
                used("GPU 1, 1g.10gb", 10),
                GpuReading {
                    load_percent: Some(50),
                    ..used("GPU 1, 1g.10gb", 20)
                },
            ]
        );
    }

    #[test]
    fn leaves_out_what_makes_no_sense() {
        let text = r#"
DCGM_FI_DEV_GPU_TEMP{gpu="0",UUID="GPU \"a\", {x}"} 9223372036854775794
DCGM_FI_DEV_GPU_UTIL{gpu="0",UUID="GPU \"a\", {x}",} NaN
DCGM_FI_DEV_FB_USED{gpu="0",UUID="GPU \"a\", {x}"} -1
DCGM_FI_DEV_FB_USED{nvswitch="3"} 5
DCGM_FI_DEV_FB_USED{gpu="0",UUID="cut off
DCGM_FI_DEV_FB_USED{gpu="0"} many
node_memory_used{gpu="0"} 5
<html>{}</html>
"#;
        assert_eq!(parse(text), [gpu("GPU 0")]);
    }
}
