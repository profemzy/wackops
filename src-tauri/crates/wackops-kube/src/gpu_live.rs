//! Live readings from the NVIDIA DCGM exporter on each GPU node, through the Kubernetes API.

use crate::KubeError;
use futures::AsyncReadExt;
use k8s_openapi::api::core::v1::Pod;
use kube::api::ListParams;
use kube::{Api, Client};
use std::collections::{BTreeMap, HashMap};
use std::time::Duration;
use wackops_domain::{GpuPartition, GpuReading};

const READ_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_BYTES: u64 = 2 * 1024 * 1024;
const DEFAULT_PORT: i32 = 9400;
const MIB: f64 = 1024.0 * 1024.0;
const MAX_MIB: f64 = 16.0 * 1024.0 * 1024.0;
const MAX_GPUS_AND_PARTITIONS: usize = 256;
const MAX_PODS: usize = 64;
const MAX_LABEL_LENGTH: usize = 253;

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
    /// Anyone who may create Pods can copy the labels of an exporter, so this kind comes first.
    pub in_daemon_set: bool,
}

/// One exporter for each node, or the one on `node`. A Service would answer for only one of them.
pub async fn list_gpu_exporters(
    client: &Client,
    node: Option<&str>,
) -> Result<Vec<GpuExporter>, KubeError> {
    let api: Api<Pod> = Api::all(client.clone());
    let params = EXPORTER_LABELS.map(|labels| {
        let params = ListParams::default().labels(labels);
        match node {
            Some(node) => params.fields(&format!("spec.nodeName={node}")),
            None => params,
        }
    });
    let (operator, chart) = tokio::try_join!(api.list(&params[0]), api.list(&params[1]))
        .map_err(KubeError::from_kube)?;
    Ok(one_per_node(
        operator.into_iter().chain(chart).filter_map(exporter),
    ))
}

fn one_per_node(exporters: impl IntoIterator<Item = GpuExporter>) -> Vec<GpuExporter> {
    let mut by_node: BTreeMap<String, GpuExporter> = BTreeMap::new();
    for exporter in exporters {
        let known = by_node.get(&exporter.node);
        let rank = |e: &GpuExporter| (e.in_daemon_set, e.ready);
        if known.is_none_or(|known| rank(&exporter) > rank(known)) {
            by_node.insert(exporter.node.clone(), exporter);
        }
    }
    by_node.into_values().collect()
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
    let owners = pod.metadata.owner_references.unwrap_or_default();
    Some(GpuExporter {
        in_daemon_set: owners.iter().any(|o| o.kind == "DaemonSet"),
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
    let Some(readings) = parse_gpu_metrics(&String::from_utf8_lossy(&raw)) else {
        return Err(KubeError::Internal(
            "the GPU exporter reports more GPUs than a node can have".into(),
        ));
    };
    if readings.is_empty() {
        return Err(KubeError::NotFound(
            "the GPU exporter answered without any GPU".into(),
        ));
    }
    Ok(readings)
}

/// Values of a GPU or a partition while its lines are read, in MiB and percent.
#[derive(Default)]
struct Usage {
    used: Option<f64>,
    free: Option<f64>,
    reserved: Option<f64>,
    total: Option<f64>,
    load: Option<f64>,
    engine_load: Option<f64>,
    pods: Vec<String>,
}

impl Usage {
    fn total(&self) -> Option<f64> {
        let parts = || Some(self.used? + self.free? + self.reserved.unwrap_or_default());
        self.total.or_else(parts)
    }

    fn load(&self) -> Option<f64> {
        self.load.or(self.engine_load)
    }
}

#[derive(Default)]
struct Gpu {
    index: String,
    usage: Usage,
    temperature: Option<f64>,
    power: Option<f64>,
    repair_failed: bool,
    last_error: Option<f64>,
    partitions: Vec<(String, Usage)>,
}

/// A shared GPU has a line for each Pod, and some of them count only that Pod.
fn keep(slot: &mut Option<f64>, value: f64, max: f64) {
    if (0.0..=max).contains(&value) {
        *slot = Some(slot.map_or(value, |known| known.max(value)));
    }
}

fn whole(value: Option<f64>) -> Option<i64> {
    value.map(|v| v.round() as i64)
}

/// Knows the metric names from before and after DCGM 4.7, which also changed their units. `None` if
/// there are more GPUs than a node can have.
fn parse_gpu_metrics(text: &str) -> Option<Vec<GpuReading>> {
    let mut gpus: Vec<(String, Gpu)> = Vec::new();
    let mut at_gpu: HashMap<String, usize> = HashMap::new();
    let mut at_partition: HashMap<(usize, String), usize> = HashMap::new();
    for (metric, labels, value) in text.lines().filter_map(parse_line) {
        let label = |name: &str| {
            let found = labels.iter().find(|(key, _)| key == name);
            found
                .map(|(_, v)| v.as_str())
                .filter(|v| !v.is_empty() && v.len() <= MAX_LABEL_LENGTH)
        };
        let Some(index) = label("gpu") else { continue };
        let id = label("UUID").unwrap_or(index).to_string();
        let gpu_at = *at_gpu.entry(id.clone()).or_insert_with(|| {
            let index = index.to_string();
            gpus.push((
                id,
                Gpu {
                    index,
                    ..Default::default()
                },
            ));
            gpus.len() - 1
        });
        let gpu = &mut gpus[gpu_at].1;
        // The exporter repeats values of the whole GPU for each of its partitions
        match metric {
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
        let usage = match label("GPU_I_ID") {
            None => &mut gpu.usage,
            Some(partition) => {
                let key = (gpu_at, partition.to_string());
                let at = *at_partition.entry(key).or_insert_with(|| {
                    let name = match label("GPU_I_PROFILE") {
                        Some(profile) => format!("{profile}, ID {partition}"),
                        None => format!("Partition {partition}"),
                    };
                    gpu.partitions.push((name, Usage::default()));
                    gpu.partitions.len() - 1
                });
                &mut gpu.partitions[at].1
            }
        };
        match metric {
            "DCGM_FI_DEV_FB_USED" => keep(&mut usage.used, value, MAX_MIB),
            "DCGM_FI_DEV_FB_USED_BYTES" => keep(&mut usage.used, value / MIB, MAX_MIB),
            "DCGM_FI_DEV_FB_FREE" => keep(&mut usage.free, value, MAX_MIB),
            "DCGM_FI_DEV_FB_FREE_BYTES" => keep(&mut usage.free, value / MIB, MAX_MIB),
            "DCGM_FI_DEV_FB_RESERVED" => keep(&mut usage.reserved, value, MAX_MIB),
            "DCGM_FI_DEV_FB_RESERVED_BYTES" => keep(&mut usage.reserved, value / MIB, MAX_MIB),
            "DCGM_FI_DEV_FB_TOTAL" => keep(&mut usage.total, value, MAX_MIB),
            "DCGM_FI_DEV_FB_CAPACITY_BYTES" => keep(&mut usage.total, value / MIB, MAX_MIB),
            "DCGM_FI_DEV_GPU_UTIL" => keep(&mut usage.load, value, 100.0),
            "DCGM_FI_DEV_GPU_UTIL_RATIO" => keep(&mut usage.load, value * 100.0, 100.0),
            "DCGM_FI_PROF_GR_ENGINE_ACTIVE" | "DCGM_FI_PROF_GR_ENGINE_UTIL_RATIO" => {
                keep(&mut usage.engine_load, value * 100.0, 100.0);
            }
            _ => {}
        }
        let pod = label("pod").or(label("pod_name"));
        let namespace = label("namespace").or(label("pod_namespace"));
        if let (Some(pod), Some(namespace)) = (pod, namespace) {
            let pod = format!("{namespace}/{pod}");
            if usage.pods.len() < MAX_PODS && !usage.pods.contains(&pod) {
                usage.pods.push(pod);
            }
        }
        if at_gpu.len() + at_partition.len() > MAX_GPUS_AND_PARTITIONS {
            return None;
        }
    }
    let readings = gpus.into_iter().map(|(id, gpu)| {
        let partitions = gpu.partitions.into_iter().enumerate();
        GpuReading {
            name: format!("GPU {}", gpu.index),
            memory_used_mib: whole(gpu.usage.used),
            memory_total_mib: whole(gpu.usage.total()),
            load_percent: whole(gpu.usage.load()),
            temperature_celsius: whole(gpu.temperature),
            power_watts: whole(gpu.power),
            repair_failed: gpu.repair_failed,
            last_error_code: whole(gpu.last_error),
            pods: gpu.usage.pods,
            partitions: partitions
                .map(|(at, (name, usage))| GpuPartition {
                    id: format!("{id}/{at}"),
                    name,
                    memory_used_mib: whole(usage.used),
                    memory_total_mib: whole(usage.total()),
                    load_percent: whole(usage.load()),
                    pods: usage.pods,
                })
                .collect(),
            id,
        }
    });
    Some(readings.collect())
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
            name: name.into(),
            ..Default::default()
        }
    }

    fn parse(text: &str) -> Vec<GpuReading> {
        let mut found = parse_gpu_metrics(text).unwrap();
        for reading in &mut found {
            reading.id.clear();
            reading.partitions.iter_mut().for_each(|p| p.id.clear());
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
    fn counts_a_shared_gpu_once() {
        let text = r#"
DCGM_FI_DEV_FB_USED{gpu="0",UUID="GPU-a",namespace="ai",pod="one"} 300
DCGM_FI_DEV_FB_USED{gpu="0",UUID="GPU-a",namespace="ai",pod="two"} 900
"#;
        assert_eq!(
            parse(text),
            [GpuReading {
                memory_used_mib: Some(900),
                pods: vec!["ai/one".into(), "ai/two".into()],
                ..gpu("GPU 0")
            }]
        );
    }

    #[test]
    fn gives_partitions_only_what_is_their_own() {
        let mut text = String::new();
        for (partition, used, load) in [(7, 10, 0.5), (8, 20, 0.0)] {
            let labels = format!(
                r#"gpu="1",UUID="GPU-b",GPU_I_PROFILE="1g.10gb",GPU_I_ID="{partition}",namespace="ai",pod="p{partition}""#
            );
            text += &format!(
                "DCGM_FI_DEV_FB_USED{{{labels}}} {used}\n\
                 DCGM_FI_DEV_FB_FREE{{{labels}}} {}\n\
                 DCGM_FI_PROF_GR_ENGINE_ACTIVE{{{labels}}} {load}\n\
                 DCGM_FI_DEV_POWER_USAGE{{{labels}}} 352\n\
                 DCGM_FI_DEV_GPU_TEMP{{{labels}}} 64\n\
                 DCGM_FI_DEV_ROW_REMAP_FAILURE{{{labels}}} 1\n\
                 DCGM_FI_DEV_XID_ERRORS{{{labels}}} 48\n",
                9728 - used
            );
        }
        let partition = |id: i64, used, load| GpuPartition {
            name: format!("1g.10gb, ID {id}"),
            memory_used_mib: Some(used),
            memory_total_mib: Some(9728),
            load_percent: Some(load),
            pods: vec![format!("ai/p{id}")],
            ..Default::default()
        };
        assert_eq!(
            parse(&text),
            [GpuReading {
                temperature_celsius: Some(64),
                power_watts: Some(352),
                repair_failed: true,
                last_error_code: Some(48),
                partitions: vec![partition(7, 10, 50), partition(8, 20, 0)],
                ..gpu("GPU 1")
            }]
        );
    }

    #[test]
    fn refuses_more_gpus_than_a_node_can_have() {
        let lines = |label: &str| -> String {
            let line = |i| format!("DCGM_FI_DEV_FB_USED{{gpu=\"0\",{label}=\"{i}\"}} 5\n");
            (0..50_000).map(line).collect()
        };
        assert_eq!(parse_gpu_metrics(&lines("UUID")), None);
        assert_eq!(parse_gpu_metrics(&lines("GPU_I_ID")), None);
        let pods = parse(&lines("namespace=\"ai\",pod"));
        assert_eq!(pods[0].pods.len(), MAX_PODS);
    }

    #[test]
    fn prefers_the_exporter_of_a_daemon_set() {
        let pod = |owners: serde_json::Value| -> Pod {
            serde_json::from_value(serde_json::json!({
                "metadata": { "name": "p", "namespace": "n", "ownerReferences": owners },
                "spec": { "nodeName": "gpu-1", "containers": [{ "name": "c", "image": "dcgm-exporter" }] }
            }))
            .unwrap()
        };
        let owner = serde_json::json!([{ "apiVersion": "apps/v1", "kind": "DaemonSet", "name": "d", "uid": "u" }]);
        let real = exporter(pod(owner)).unwrap();
        let copied = GpuExporter {
            ready: true,
            ..exporter(pod(serde_json::json!([]))).unwrap()
        };
        for list in [[real.clone(), copied.clone()], [copied, real.clone()]] {
            assert_eq!(one_per_node(list), std::slice::from_ref(&real));
        }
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
