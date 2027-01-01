use crate::WackOpsEngine;
use futures::stream::{self, StreamExt};
use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};
use tokio::time::timeout_at;
use wackops_domain::{
    ContextId, ErrorDetail, Generation, GpuLive, GpuNodeReadings, GpuReading, IncidentFinding,
    NamespaceScope, RbacCheckRequest, RbacVerdict, ScopedResponse,
};
use wackops_graph::gpu_repair_findings;
use wackops_kube::KubeError;
use wackops_kube::client::check_rbac;
use wackops_kube::gpu_live::{GpuExporter, list_gpu_exporters, read_gpu_exporter};

const READS_AT_ONCE: usize = 32;
/// Shorter than the time between two reads of the GPU view.
const READ_LIMIT: Duration = Duration::from_secs(12);
/// Home and Incident Lens do not wait longer than this for GPU data.
const FAULTS_LIMIT: Duration = Duration::from_secs(2);

impl WackOpsEngine {
    pub fn set_gpu_live(&self, context_id: &ContextId, on: bool) -> Result<(), String> {
        self.storage
            .set_gpu_live_enabled(context_id.as_str(), on)
            .map_err(|e| e.to_string())
    }

    /// Live data of all nodes, or only of `node`.
    pub async fn get_gpu_live(
        &self,
        context_id: &ContextId,
        generation: Generation,
        node: Option<&str>,
    ) -> ScopedResponse<GpuLive> {
        let start = Instant::now();
        let scope = NamespaceScope::AllNamespaces;
        let live = self.read_gpu_live(context_id, READ_LIMIT, node).await;
        let duration_ms = start.elapsed().as_millis() as u64;
        match live {
            Ok(live) => {
                ScopedResponse::live(context_id.clone(), generation, scope, live, duration_ms)
            }
            Err(e) => ScopedResponse::failure(
                context_id.clone(),
                generation,
                scope,
                e.to_request_state(),
                e.to_error_detail(),
                // So that the user can still turn it off
                Some(GpuLive {
                    enabled: true,
                    nodes: Vec::new(),
                }),
                None,
                duration_ms,
            ),
        }
    }

    /// GPUs with broken memory, on the nodes that answer in time. The GPU view says which do not.
    pub(crate) async fn gpu_faults(&self, context_id: &ContextId) -> Vec<IncidentFinding> {
        let live = self.read_gpu_live(context_id, FAULTS_LIMIT, None).await;
        gpu_repair_findings(context_id, &live.unwrap_or_default())
    }

    async fn read_gpu_live(
        &self,
        context_id: &ContextId,
        limit: Duration,
        node: Option<&str>,
    ) -> Result<GpuLive, KubeError> {
        let is_wanted = |name: &str| node.is_none_or(|node| node == name);
        let deadline = Instant::now() + limit;
        let enabled = self.storage.gpu_live_enabled(context_id.as_str());
        if !enabled.map_err(|e| KubeError::Internal(e.to_string()))? {
            return Ok(GpuLive::default());
        }
        if let Some(demo) = self.demo_clusters.read().await.get(context_id) {
            if demo.simulated_offline {
                return Err(KubeError::Offline("simulated".into()));
            }
            let mut nodes = demo.gpu_readings();
            nodes.retain(|n| is_wanted(&n.node));
            return Ok(GpuLive {
                enabled: true,
                nodes,
            });
        }
        let prepare = async {
            let client = self.get_or_build_client(context_id).await?;
            let mut exporters = list_gpu_exporters(&client).await?;
            exporters.retain(|e| is_wanted(&e.node));
            let denied = denied_namespaces(&client, context_id, &exporters).await;
            Ok((client, exporters, denied))
        };
        let (client, exporters, denied) = timeout_at(deadline.into(), prepare)
            .await
            .map_err(|_| KubeError::Timeout("looking for GPU exporters took too long".into()))??;
        let (client, denied) = (&client, &denied);
        let read =
            |exporter: GpuExporter| async move { read_node(client, &exporter, denied).await };
        Ok(GpuLive {
            enabled: true,
            nodes: read_all(exporters, deadline, read).await,
        })
    }
}

/// Reads what it can until the deadline, and says which nodes are missing.
async fn read_all<F>(
    exporters: Vec<GpuExporter>,
    deadline: Instant,
    read: impl Fn(GpuExporter) -> F,
) -> Vec<GpuNodeReadings>
where
    F: Future<Output = Result<Vec<GpuReading>, ErrorDetail>>,
{
    let reads = exporters.into_iter().map(|exporter| {
        let reading = read(exporter.clone());
        async move {
            let result = match timeout_at(deadline.into(), reading).await {
                Ok(result) => result,
                Err(_) => Err(ErrorDetail::new(
                    "TIMEOUT",
                    "There was not enough time to read this node.",
                    None,
                    true,
                    None,
                )),
            };
            let (gpus, error) = match result {
                Ok(gpus) => (gpus, None),
                Err(error) => (Vec::new(), Some(error)),
            };
            GpuNodeReadings {
                exporter: format!("{}/{}", exporter.namespace, exporter.pod),
                node: exporter.node,
                gpus,
                error,
            }
        }
    });
    let mut nodes: Vec<GpuNodeReadings> = stream::iter(reads)
        .buffer_unordered(READS_AT_ONCE)
        .collect()
        .await;
    nodes.sort_by(|a, b| a.node.cmp(&b.node));
    nodes
}

async fn denied_namespaces(
    client: &kube::Client,
    context_id: &ContextId,
    exporters: &[GpuExporter],
) -> BTreeMap<String, ErrorDetail> {
    let namespaces: BTreeSet<&str> = exporters.iter().map(|e| e.namespace.as_str()).collect();
    let mut denied = BTreeMap::new();
    for namespace in namespaces {
        let request = RbacCheckRequest {
            context_id: context_id.clone(),
            namespace: Some(namespace.into()),
            verb: "get".into(),
            group: String::new(),
            resource: "pods".into(),
            subresource: Some("proxy".into()),
            name: None,
        };
        if let RbacVerdict::Denied { .. } = check_rbac(client, &request).await {
            denied.insert(namespace.into(), proxy_denied(namespace));
        }
    }
    denied
}

async fn read_node(
    client: &kube::Client,
    exporter: &GpuExporter,
    denied: &BTreeMap<String, ErrorDetail>,
) -> Result<Vec<GpuReading>, ErrorDetail> {
    if !exporter.ready {
        return Err(ErrorDetail::new(
            "GPU_EXPORTER_NOT_READY",
            format!("The exporter Pod {} is not ready.", exporter.pod),
            None,
            true,
            None,
        ));
    }
    if let Some(error) = denied.get(&exporter.namespace) {
        return Err(error.clone());
    }
    read_gpu_exporter(client, exporter)
        .await
        .map_err(|e| e.to_error_detail())
}

fn proxy_denied(namespace: &str) -> ErrorDetail {
    ErrorDetail::new(
        "FORBIDDEN",
        format!(
            "Your account may not read the exporter. It needs \"get\" on \"pods/proxy\" in namespace {namespace}."
        ),
        Some(403),
        false,
        None,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_slow_node_does_not_hold_up_the_others() {
        let exporters = (0..20).map(|i| GpuExporter {
            namespace: "gpu-operator".into(),
            pod: format!("exporter-{i}"),
            node: format!("gpu-{i:02}"),
            port: 9400,
            ready: true,
            in_daemon_set: true,
        });
        let deadline = Instant::now() + Duration::from_millis(100);
        let read = |exporter: GpuExporter| async move {
            match exporter.node.as_str() {
                "gpu-03" => std::future::pending().await,
                _ => Ok(vec![GpuReading::default()]),
            }
        };
        let nodes = read_all(exporters.collect(), deadline, read).await;
        let missing: Vec<&str> = nodes
            .iter()
            .filter(|n| n.error.is_some())
            .map(|n| n.node.as_str())
            .collect();
        assert_eq!((nodes.len(), missing), (20, vec!["gpu-03"]));
    }
}
