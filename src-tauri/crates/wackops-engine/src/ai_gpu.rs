//! What the AI reads about GPUs.

use crate::ai_orchestrator::left_out;
use wackops_domain::{
    GpuCounts, GpuLive, GpuNode, GpuPod, GpuPodDetails, GpuReading, GpuSharing, GpuSlots, GpuUnit,
    ResourceRef, StartStep, StartStepKind, StartStepState,
};

const MAX_NODES: usize = 12;
const MAX_PODS: usize = 10;

pub(crate) fn gpu_text(
    pod: Option<&GpuPodDetails>,
    nodes: &[GpuNode],
    live: Option<&GpuLive>,
) -> String {
    let mut lines = Vec::new();
    if let Some(details) = pod {
        describe_pod(details, &mut lines);
    }
    for node in nodes.iter().take(MAX_NODES) {
        describe_node(node, &mut lines);
    }
    lines.extend(left_out(nodes.len(), MAX_NODES));
    match live {
        Some(live) if live.enabled => {
            for node in &live.nodes {
                lines.push(format!("Measured now on node {}:", node.node));
                lines.extend(node.gpus.iter().map(describe_reading));
                if node.error.is_some() {
                    lines.push("  could not be read".into());
                }
            }
            if live.nodes.is_empty() {
                lines.push("Measured now: nothing, no exporter answered".into());
            }
        }
        Some(_) => lines.push(
            "Memory in use, load, temperature and power: unknown, because live GPU data is turned off in WackOps"
                .into(),
        ),
        None => {}
    }
    lines.join("\n")
}

/// The Node and the Pods that the text names.
pub(crate) fn gpu_refs(pod: Option<&GpuPodDetails>, nodes: &[GpuNode]) -> Vec<ResourceRef> {
    let of_node = |n: &GpuNode| {
        let held = n.pods.iter().take(MAX_PODS).map(|p| p.target.clone());
        let platform = n.platform.iter().map(|p| p.target.clone());
        std::iter::once(n.target.clone())
            .chain(held)
            .chain(platform)
            .collect::<Vec<_>>()
    };
    pod.map(|p| p.pod.target.clone())
        .into_iter()
        .chain(nodes.iter().take(MAX_NODES).flat_map(of_node))
        .collect()
}

fn describe_pod(details: &GpuPodDetails, lines: &mut Vec<String>) {
    let GpuPodDetails {
        pod,
        server,
        runtime_class,
        start,
    } = details;
    lines.push(format!(
        "This Pod asks for {}",
        if pod.requests.is_empty() {
            "no GPU".into()
        } else {
            requests(&pod.requests)
        }
    ));
    if let Some(server) = server {
        lines.push(format!("  AI server: {server}"));
    }
    if let Some(service) = &pod.service {
        lines.push(format!("  Belongs to the AI service: {service}"));
    }
    if let Some(class) = runtime_class {
        lines.push(format!("  Runtime class: {class}"));
    }
    if let Some(reason) = &pod.unscheduled_reason {
        lines.push(format!("  Has no node: {reason}"));
    }
    lines.extend(start.iter().map(describe_step));
}

fn describe_step(step: &StartStep) -> String {
    let what = match step.kind {
        StartStepKind::ModelFiles => "fetch the model files",
        StartStepKind::Load => "load the model, until the Pod is ready",
    };
    let state = match step.state {
        StartStepState::Waiting => "not started",
        StartStepState::Running => "still running",
        StartStepState::Done => "done",
        StartStepState::Failed => "failed",
        StartStepState::LostReady => "was done, but the Pod is no longer ready",
    };
    let time = step.seconds.map(|s| format!(", {s} s"));
    let code = step.exit_code.map(|c| format!(", exit code {c}"));
    format!(
        "  Start, {what} ({}): {state}{}{}",
        step.container,
        time.unwrap_or_default(),
        code.unwrap_or_default()
    )
}

fn describe_node(node: &GpuNode, lines: &mut Vec<String>) {
    let mut facts = vec![
        node.status_label.clone(),
        node.model.clone().unwrap_or("GPU model unknown".into()),
    ];
    facts.extend(node.gpu_count.map(|n| format!("physical GPUs: {n}")));
    facts.extend(node.memory_mib.map(|m| format!("{m} MiB memory per GPU")));
    facts.extend(node.driver_version.as_ref().map(|v| format!("driver {v}")));
    facts.extend(node.cuda_version.as_ref().map(|v| format!("CUDA {v}")));
    lines.push(format!("Node {}: {}", node.target.name, facts.join(", ")));
    if !node.accepts_pods {
        lines.push("  Takes no new Pods".into());
    }
    if let Some(sharing) = node.sharing {
        lines.push(format!("  Sharing: {}", describe_sharing(sharing)));
    }
    lines.extend(node.slots.iter().map(describe_slots));
    lines.extend(node.pods.iter().take(MAX_PODS).map(describe_holder));
    lines.extend(left_out(node.pods.len(), MAX_PODS));
    for p in &node.platform {
        lines.push(format!(
            "  {}: {} ({})",
            p.role,
            p.status_label,
            full_name(&p.target)
        ));
    }
}

fn describe_sharing(sharing: GpuSharing) -> &'static str {
    match sharing {
        GpuSharing::Exclusive => "none, each GPU belongs to one Pod",
        GpuSharing::TimeSlicing => {
            "time-slicing, Pods take turns on a GPU and its memory is not divided"
        }
        GpuSharing::Mps => "MPS, Pods use a GPU at the same time, each with a share of its memory",
        GpuSharing::Mig => "MIG, each GPU is split into partitions with their own memory",
    }
}

fn describe_slots(slots: &GpuSlots) -> String {
    let unit = match slots.unit {
        GpuUnit::Gpu => "whole GPUs",
        GpuUnit::Share => "shares of a GPU",
        GpuUnit::Partition => "partitions of a GPU",
    };
    let held = slots.requested.map_or(
        "how many are held is unknown, because the Pods could not be read".into(),
        |n| format!("{n} held by Pods"),
    );
    format!(
        "  {} ({unit}): {} offered to Pods, {held}",
        slots.resource, slots.allocatable
    )
}

fn describe_holder(pod: &GpuPod) -> String {
    format!(
        "  Held by [Pod/{}] in {}: {}, {}",
        pod.target.name,
        pod.target.namespace.as_deref().unwrap_or("<cluster>"),
        requests(&pod.requests),
        pod.status_label
    )
}

fn describe_reading(gpu: &GpuReading) -> String {
    let of = |used: Option<i64>, total: Option<i64>| match (used, total) {
        (Some(used), Some(total)) => Some(format!("{used} of {total} MiB memory in use")),
        (Some(used), None) => Some(format!("{used} MiB memory in use")),
        _ => None,
    };
    let pods = |pods: &[String]| (!pods.is_empty()).then(|| format!("Pods: {}", pods.join(" ")));
    let mut facts = Vec::new();
    facts.extend(of(gpu.memory_used_mib, gpu.memory_total_mib));
    facts.extend(gpu.load_percent.map(|v| format!("load {v}%")));
    facts.extend(gpu.temperature_celsius.map(|v| format!("{v} °C")));
    facts.extend(gpu.power_watts.map(|v| format!("{v} W")));
    facts.extend(pods(&gpu.pods));
    if gpu.repair_failed {
        facts.push("broken memory that could not be replaced".into());
    }
    facts.extend(gpu.last_error_code.map(|code| {
        format!("last driver error XID {code}, which may be old and can come from a program")
    }));
    for part in &gpu.partitions {
        let mut of_part = Vec::new();
        of_part.extend(of(part.memory_used_mib, part.memory_total_mib));
        of_part.extend(part.load_percent.map(|v| format!("load {v}%")));
        of_part.extend(pods(&part.pods));
        facts.push(format!("partition {} ({})", part.name, of_part.join(", ")));
    }
    if facts.is_empty() {
        facts.push("no values reported".into());
    }
    format!("  {}: {}", gpu.name, facts.join("; "))
}

fn requests(counts: &GpuCounts) -> String {
    let all: Vec<_> = counts
        .iter()
        .map(|(name, n)| format!("{n} x {name}"))
        .collect();
    all.join(" and ")
}

fn full_name(target: &ResourceRef) -> String {
    match &target.namespace {
        Some(namespace) => format!("{namespace}/{}", target.name),
        None => target.name.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn target(kind: &str, name: &str) -> Value {
        json!({ "contextId": "c", "apiVersion": "v1", "kind": kind, "plural": "", "namespace": if kind == "Node" { None } else { Some("ai") }, "name": name, "uid": name, "resourceVersion": null })
    }

    fn pod(name: &str) -> Value {
        json!({ "target": target("Pod", name), "service": "chat", "gpus": 1, "requests": { "nvidia.com/gpu": 1 },
            "ready": true, "health": "healthy", "statusLabel": "Running", "unscheduledReason": null })
    }

    fn node(changes: Value) -> GpuNode {
        let mut node = json!({
            "target": target("Node", "gpu-1"), "health": "healthy", "statusLabel": "Ready", "acceptsPods": true,
            "model": "RTX 4090", "family": null, "memoryMib": 24564, "driverVersion": "580.1", "cudaVersion": null,
            "gpuCount": 1, "sharing": "timeSlicing", "pods": [pod("chat-0")], "platform": [],
            "slots": [{ "resource": "nvidia.com/gpu", "unit": "share", "capacity": 4, "allocatable": 4, "requested": 1 }]
        });
        node.as_object_mut()
            .unwrap()
            .extend(changes.as_object().unwrap().clone());
        serde_json::from_value(node).unwrap()
    }

    #[test]
    fn the_ai_reads_what_a_pod_holds_with_whom_and_how_it_runs() {
        let details: GpuPodDetails = serde_json::from_value(json!({
            "pod": pod("chat-0"), "server": "vLLM", "runtimeClass": "nvidia",
            "start": [
                { "kind": "modelFiles", "container": "storage", "state": "done", "seconds": 30, "exitCode": null },
                { "kind": "load", "container": "main", "state": "failed", "seconds": null, "exitCode": 1 }
            ]
        }))
        .unwrap();
        let live: GpuLive = serde_json::from_value(json!({ "enabled": true, "nodes": [{
            "node": "gpu-1", "exporter": "gpu/dcgm", "error": null, "gpus": [{
                "id": "GPU-a", "name": "GPU 0", "memoryUsedMib": 23000, "memoryTotalMib": 24564, "loadPercent": 98,
                "temperatureCelsius": 71, "powerWatts": null, "repairFailed": true, "lastErrorCode": 79,
                "pods": ["ai/chat-0"], "partitions": []
            }]
        }] }))
        .unwrap();
        let nodes = [node(json!({}))];
        let expected = [
            "This Pod asks for 1 x nvidia.com/gpu",
            "  AI server: vLLM",
            "  Belongs to the AI service: chat",
            "  Runtime class: nvidia",
            "  Start, fetch the model files (storage): done, 30 s",
            "  Start, load the model, until the Pod is ready (main): failed, exit code 1",
            "Node gpu-1: Ready, RTX 4090, physical GPUs: 1, 24564 MiB memory per GPU, driver 580.1",
            "  Sharing: time-slicing, Pods take turns on a GPU and its memory is not divided",
            "  nvidia.com/gpu (shares of a GPU): 4 offered to Pods, 1 held by Pods",
            "  Held by [Pod/chat-0] in ai: 1 x nvidia.com/gpu, Running",
            "Measured now on node gpu-1:",
            "  GPU 0: 23000 of 24564 MiB memory in use; load 98%; 71 °C; Pods: ai/chat-0; broken memory that could not be replaced; last driver error XID 79, which may be old and can come from a program",
        ];
        let text = gpu_text(Some(&details), &nodes, Some(&live));
        assert_eq!(text.lines().collect::<Vec<_>>(), expected);
        let named = gpu_refs(Some(&details), &nodes);
        let named: Vec<_> = named.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(named, ["chat-0", "gpu-1", "chat-0"]);
    }

    #[test]
    fn the_ai_reads_what_is_unknown_or_left_out() {
        let slots = json!([{ "resource": "nvidia.com/gpu", "unit": "gpu", "capacity": 1, "allocatable": 1, "requested": null }]);
        let platform = json!([{ "role": "Device plugin", "target": target("Pod", "plugin"), "health": "danger", "statusLabel": "CrashLoopBackOff" }]);
        let holders: Vec<_> = (0..12).map(|i| pod(&format!("p-{i}"))).collect();
        let unknown = node(json!({
            "acceptsPods": false, "model": null, "memoryMib": null, "driverVersion": null, "gpuCount": null,
            "sharing": null, "slots": slots, "pods": holders, "platform": platform
        }));
        let text = gpu_text(None, &vec![unknown; 14], Some(&GpuLive::default()));
        for part in [
            "Node gpu-1: Ready, GPU model unknown\n  Takes no new Pods\n",
            "1 offered to Pods, how many are held is unknown, because the Pods could not be read",
            "  Held by [Pod/p-9] in ai: 1 x nvidia.com/gpu, Running\n  - (2 more, not listed)\n  Device plugin: CrashLoopBackOff (ai/plugin)",
            "\n  - (2 more, not listed)\nMemory in use, load, temperature and power: unknown, because live GPU data is turned off",
        ] {
            assert!(text.contains(part), "{part}\n{text}");
        }
        let silent = json!({ "enabled": true, "nodes": [{ "node": "gpu-1", "exporter": "x/y", "gpus": [], "error":
            { "code": "TIMEOUT", "message": "m", "httpStatus": null, "retryable": true, "nextStep": null, "correlationId": "c" } }] });
        let silent: GpuLive = serde_json::from_value(silent).unwrap();
        assert!(gpu_text(None, &[], Some(&silent)).ends_with("gpu-1:\n  could not be read"));
        assert_eq!(gpu_text(None, &[], None), "");
    }
}
