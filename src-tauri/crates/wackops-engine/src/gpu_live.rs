use crate::WackOpsEngine;
use futures::stream::{self, StreamExt};
use std::collections::BTreeMap;
use std::time::{Duration, Instant};
use wackops_domain::{
    ContextId, ErrorDetail, Generation, GpuLive, GpuNodeReadings, IncidentFinding, NamespaceScope,
    RbacCheckRequest, RbacVerdict, ScopedResponse,
};
use wackops_graph::gpu_repair_findings;
use wackops_kube::KubeError;
use wackops_kube::client::check_rbac;
use wackops_kube::gpu_live::{GpuExporter, list_gpu_exporters, read_gpu_exporter};

const READS_AT_ONCE: usize = 8;
/// Home and Incident Lens do not wait longer than this for GPU data.
const FAULTS_TIMEOUT: Duration = Duration::from_secs(2);

impl WackOpsEngine {
    pub fn set_gpu_live(&self, context_id: &ContextId, on: bool) -> Result<(), String> {
        self.storage
            .set_gpu_live_enabled(context_id.as_str(), on)
            .map_err(|e| e.to_string())
    }

    pub async fn get_gpu_live(
        &self,
        context_id: &ContextId,
        generation: Generation,
    ) -> ScopedResponse<GpuLive> {
        let start = Instant::now();
        let scope = NamespaceScope::AllNamespaces;
        let live = self.read_gpu_live(context_id).await;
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

    /// GPUs with broken memory. Empty if live data is off or could not be read, which the GPU view
    /// explains.
    pub(crate) async fn gpu_faults(&self, context_id: &ContextId) -> Vec<IncidentFinding> {
        let read = tokio::time::timeout(FAULTS_TIMEOUT, self.read_gpu_live(context_id));
        match read.await {
            Ok(Ok(live)) => gpu_repair_findings(context_id, &live),
            _ => Vec::new(),
        }
    }

    async fn read_gpu_live(&self, context_id: &ContextId) -> Result<GpuLive, KubeError> {
        let enabled = self.storage.gpu_live_enabled(context_id.as_str());
        if !enabled.map_err(|e| KubeError::Internal(e.to_string()))? {
            return Ok(GpuLive::default());
        }
        if let Some(demo) = self.demo_clusters.read().await.get(context_id) {
            if demo.simulated_offline {
                return Err(KubeError::Offline("simulated".into()));
            }
            return Ok(GpuLive {
                enabled: true,
                nodes: demo.gpu_readings(),
            });
        }
        let client = self.get_or_build_client(context_id).await?;
        let exporters = list_gpu_exporters(&client).await?;

        let mut denied: BTreeMap<String, ErrorDetail> = BTreeMap::new();
        let mut checked: Vec<&str> = Vec::new();
        for exporter in &exporters {
            let namespace = exporter.namespace.as_str();
            if checked.contains(&namespace) {
                continue;
            }
            checked.push(namespace);
            let request = RbacCheckRequest {
                context_id: context_id.clone(),
                namespace: Some(namespace.into()),
                verb: "get".into(),
                group: String::new(),
                resource: "pods".into(),
                subresource: Some("proxy".into()),
                name: None,
            };
            if let RbacVerdict::Denied { .. } = check_rbac(&client, &request).await {
                denied.insert(namespace.into(), proxy_denied(namespace));
            }
        }

        let (client, denied) = (&client, &denied);
        let mut nodes: Vec<GpuNodeReadings> = stream::iter(exporters)
            .map(async |exporter| {
                let (gpus, error) = match read_node(client, &exporter, denied).await {
                    Ok(gpus) => (gpus, None),
                    Err(error) => (Vec::new(), Some(error)),
                };
                GpuNodeReadings {
                    node: exporter.node,
                    gpus,
                    error,
                }
            })
            .buffer_unordered(READS_AT_ONCE)
            .collect()
            .await;
        nodes.sort_by(|a, b| a.node.cmp(&b.node));
        Ok(GpuLive {
            enabled: true,
            nodes,
        })
    }
}

async fn read_node(
    client: &kube::Client,
    exporter: &GpuExporter,
    denied: &BTreeMap<String, ErrorDetail>,
) -> Result<Vec<wackops_domain::GpuReading>, ErrorDetail> {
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
