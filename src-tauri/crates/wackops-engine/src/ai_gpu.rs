//! What the AI reads about GPUs.

use crate::ai_orchestrator::left_out;
use std::cmp::Reverse;
use std::collections::BTreeSet;
use wackops_domain::{
    GpuClusterUse, GpuCounts, GpuLive, GpuNode, GpuNodeReadings, GpuPod, GpuPodDetails, GpuReading,
    GpuSharing, GpuSlots, GpuUnit, HealthStatus, ResourceRef, StartStep, StartStepKind,
    StartStepState,
};

const MAX_NODES: usize = 12;
const MAX_PODS: usize = 10;
/// The Pods that hold GPUs are listed before, so a reading only has to name some.
const MAX_PODS_OF_READING: usize = 3;

/// What an attachment says about GPUs.
#[derive(Clone, Copy, Default)]
pub(crate) struct GpuEvidence<'a> {
    pub pod: Option<&'a GpuPodDetails>,
    pub nodes: &'a [GpuNode],
    pub cluster: Option<&'a GpuClusterUse>,
    pub live: Option<&'a GpuLive>,
}

impl<'a> GpuEvidence<'a> {
    pub(crate) fn text(&self) -> String {
        let mut lines = Vec::new();
        if let Some(details) = self.pod {
            describe_pod(details, &mut lines);
        }
        if let Some(cluster) = self.cluster {
            describe_cluster(cluster, self.nodes, &mut lines);
        }
        for node in self.shown_nodes() {
            describe_node(node, &mut lines);
        }
        lines.extend(left_out(self.nodes.len(), MAX_NODES));
        lines.extend(self.describe_live());
        // Some texts are from the cluster, and must not look like lines of WackOps
        let one_line = |line: &String| line.replace(['\n', '\r'], " ");
        lines.iter().map(one_line).collect::<Vec<_>>().join("\n")
    }

    /// The Node and the Pods that the text names.
    pub(crate) fn refs(&self) -> Vec<ResourceRef> {
        let of_node = |n: &GpuNode| {
            let held = n.pods.iter().take(MAX_PODS).map(|p| p.target.clone());
            let platform = n.platform.iter().map(|p| p.target.clone());
            std::iter::once(n.target.clone())
                .chain(held)
                .chain(platform)
                .collect::<Vec<_>>()
        };
        self.pod
            .map(|p| p.pod.target.clone())
            .into_iter()
            .chain(self.shown_nodes().into_iter().flat_map(of_node))
            .collect()
    }

    /// The ones with the most room for the Pod first.
    fn shown_nodes(&self) -> Vec<&'a GpuNode> {
        let mut nodes: Vec<_> = self.nodes.iter().collect();
        if let Some(details) = self.pod {
            nodes.sort_by_key(|node| Reverse(room_for(&details.pod.requests, node)));
        }
        nodes.truncate(MAX_NODES);
        nodes
    }

    fn describe_live(&self) -> Vec<String> {
        const NUMBERS: &str = "Memory in use, load, temperature and power";
        let Some(live) = self.live else {
            return vec![format!("{NUMBERS}: unknown, not read or could not be read")];
        };
        if !live.enabled {
            return vec![format!(
                "{NUMBERS}: unknown, because live GPU data is turned off in WackOps"
            )];
        }
        if live.nodes.is_empty() {
            return vec![format!(
                "{NUMBERS}: unknown, because WackOps found no NVIDIA DCGM exporter on this node"
            )];
        }
        live.nodes.iter().flat_map(describe_readings).collect()
    }
}

/// Whether the node takes Pods, and how much of what they ask for is free.
fn room_for(requests: &GpuCounts, node: &GpuNode) -> (bool, i64) {
    let free_of = |name: &String| {
        let slots = node.slots.iter().find(|s| s.resource == *name);
        slots.and_then(free).unwrap_or(0)
    };
    let asked = requests.iter().filter(|(_, n)| **n > 0);
    let free = asked.map(|(name, _)| free_of(name)).min();
    (node.accepts_pods, free.unwrap_or(0))
}

fn free(slots: &GpuSlots) -> Option<i64> {
    Some((slots.allocatable - slots.requested?).max(0))
}

fn describe_pod(details: &GpuPodDetails, lines: &mut Vec<String>) {
    let GpuPodDetails {
        pod,
        server,
        runtime_class,
        start,
    } = details;
    lines.push(if pod.requests.is_empty() {
        "WackOps found no GPU that this Pod asks for, as a resource or with a ResourceClaim (API resource.k8s.io/v1)".into()
    } else {
        format!("This Pod asks for {}", requests(&pod.requests))
    });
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
    // A container that runs again has the code of the run before
    let code = step.exit_code.map(|c| format!(", last exit code {c}"));
    format!(
        "  Start, {what} ({}): {state}{}{}",
        step.container,
        time.unwrap_or_default(),
        code.unwrap_or_default()
    )
}

fn describe_cluster(cluster: &GpuClusterUse, nodes: &[GpuNode], lines: &mut Vec<String>) {
    let Some(totals) = &cluster.totals else {
        lines.push("GPUs of the cluster: unknown, because the nodes or what a DRA driver offers could not be read".into());
        return;
    };
    if nodes.is_empty() {
        lines.push("No node of the cluster has a GPU that Kubernetes knows".into());
    } else {
        let used = match (totals.requested, totals.largest_free, totals.free_shares) {
            (Some(held), Some(largest), Some(shares)) => format!(
                "{held} held by Pods, at most {largest} whole GPUs free on one node, {shares} shares or partitions free"
            ),
            _ => {
                "how many are held is unknown, because not all Pods or ResourceClaims could be read"
                    .into()
            }
        };
        lines.push(format!(
            "GPUs of the cluster, with shares and partitions: {} offered to Pods, {used}",
            totals.allocatable
        ));
    }
    let waiting = cluster
        .waiting
        .map_or("unknown, because not all Pods could be read".into(), |n| {
            format!("{n}, with this one")
        });
    lines.push(format!("Pods without a node that ask for GPUs: {waiting}"));
    let closed = nodes.iter().filter(|n| !n.accepts_pods).count();
    if closed > 0 {
        lines.push(format!("GPU nodes that take no new Pods: {closed}"));
    }
}

fn describe_node(node: &GpuNode, lines: &mut Vec<String>) {
    let memory = describe_memory(node);
    let facts = [
        Some(node.status_label.clone()),
        node.model.clone(),
        node.gpu_count.map(|n| format!("physical GPUs: {n}")),
        memory.clone(),
        node.driver_version.as_ref().map(|v| format!("driver {v}")),
        node.cuda_version.as_ref().map(|v| format!("CUDA {v}")),
    ];
    let facts: Vec<_> = facts.into_iter().flatten().collect();
    lines.push(format!("Node {}: {}", node.target.name, facts.join(", ")));
    let unknown: Vec<_> = [
        ("GPU model", node.model.is_none()),
        ("number of physical GPUs", node.gpu_count.is_none()),
        ("memory of a GPU", memory.is_none()),
        ("driver version", node.driver_version.is_none()),
        ("how Pods share GPUs", node.sharing.is_none()),
    ]
    .into_iter()
    .filter_map(|(what, is_unknown)| is_unknown.then_some(what))
    .collect();
    if !unknown.is_empty() {
        lines.push(format!("  Unknown: {}", unknown.join(", ")));
    }
    if !node.accepts_pods {
        lines.push("  Takes no new Pods".into());
    }
    if node.devices_unknown {
        lines.push("  Dynamic Resource Allocation (DRA) may offer more GPUs on this node. WackOps does not know them, because the ResourceSlices could not be read or are just being updated".into());
    } else if node.slots.iter().all(|s| s.capacity == 0) {
        lines.push("  Kubernetes offers no GPU of this node to new Pods. Its device plugin or DRA driver may be missing or broken, unless the GPUs go to virtual machines".into());
    }
    if let Some(sharing) = node.sharing {
        lines.push(format!("  Sharing: {}", describe_sharing(sharing)));
    }
    if node.slots.iter().any(|s| s.is_device) {
        lines.push(
            "  Dynamic Resource Allocation (DRA) gives Pods GPUs of this node through ResourceClaims"
                .into(),
        );
    }
    lines.extend(node.slots.iter().map(|slots| describe_slots(slots, node)));
    lines.extend(node.pods.iter().take(MAX_PODS).map(describe_holder));
    lines.extend(left_out(node.pods.len(), MAX_PODS));
    for p in &node.platform {
        lines.push(format!(
            "  {}: {} ({})",
            p.role,
            state(&p.status_label, p.health == HealthStatus::Healthy),
            full_name(&p.target)
        ));
    }
}

/// The node reports the memory of a whole GPU, unless it offers every partition as if it were a GPU.
fn describe_memory(node: &GpuNode) -> Option<String> {
    let mut parts = node.slots.iter().filter(|s| s.unit == GpuUnit::Partition);
    // What AMD reports for its partitions is not known
    if parts.clone().any(|s| s.resource.starts_with("amd.com/")) {
        return None;
    }
    let of = match parts.any(|s| s.resource.ends_with("/gpu")) {
        true => "partition",
        false => "whole GPU",
    };
    let mib = node.memory_mib?;
    Some(format!("{mib} MiB memory per {of}"))
}

/// A Pod can be running without being ready, for example after its node died.
fn state(status_label: &str, is_ready: bool) -> &str {
    match status_label {
        "Running" if !is_ready => "Not ready",
        label => label,
    }
}

fn describe_sharing(sharing: GpuSharing) -> &'static str {
    match sharing {
        GpuSharing::Exclusive => "none, each GPU belongs to one Pod",
        GpuSharing::TimeSlicing => {
            "time-slicing, Pods take turns on a GPU and its memory is not divided"
        }
        GpuSharing::Mps => "MPS, Pods use a GPU at the same time, each with a share of its memory",
        GpuSharing::Mig => "MIG, GPUs are split into partitions with their own memory",
    }
}

fn describe_slots(slots: &GpuSlots, node: &GpuNode) -> String {
    let devices = node.pods.iter().flat_map(|p| &p.devices);
    let tainted = devices.filter(|d| d.is_tainted && d.resource == slots.resource);
    let tainted: BTreeSet<_> = tainted.map(|d| &d.name).collect();
    let tainted = match tainted.len() {
        0 => String::new(),
        1 => ", 1 of the held ones has a taint and goes to no new Pod".into(),
        count => format!(", {count} of the held ones have a taint and go to no new Pod"),
    };
    let unit = match slots.unit {
        GpuUnit::Gpu => "whole GPUs",
        GpuUnit::Share => "shares of a GPU",
        GpuUnit::Partition => "partitions of a GPU",
    };
    let used = match (slots.requested, free(slots)) {
        (Some(held), Some(free)) => format!("{held} held by Pods, {free} free"),
        _ => "how many are held is unknown, because not all Pods or ResourceClaims could be read"
            .into(),
    };
    let lost = slots.capacity - slots.allocatable;
    let lost = match slots.requested {
        _ if lost <= 0 => String::new(),
        _ if slots.is_device => {
            format!(", {lost} more with a taint that keeps new Pods away")
        }
        Some(held) if held > slots.allocatable => {
            format!(", {lost} no longer offered, and running Pods may still hold some")
        }
        _ => format!(", {lost} more not offered to new Pods, which the device plugin decides"),
    };
    format!(
        "  {} ({unit}): {} offered to Pods, {used}{tainted}{lost}",
        slots.resource, slots.allocatable
    )
}

fn describe_holder(pod: &GpuPod) -> String {
    format!(
        "  Held by [Pod/{}] in {}: {}, {}{}{}",
        pod.target.name,
        pod.target.namespace.as_deref().unwrap_or("<cluster>"),
        requests(&pod.requests),
        state(&pod.status_label, pod.ready),
        match pod.devices.iter().map(|d| d.other_pods).max() {
            Some(others) if others > 0 =>
                format!(", shared with {others} more through a ResourceClaim"),
            _ => String::new(),
        },
        match pod.devices.iter().filter(|d| d.is_tainted).count() {
            0 => String::new(),
            count => format!(", {count} of its GPUs with a taint that keeps new Pods away"),
        }
    )
}

fn describe_readings(node: &GpuNodeReadings) -> Vec<String> {
    if let Some(error) = &node.error {
        return vec![format!(
            "Memory in use, load, temperature and power on node {}: unknown, could not be read ({})",
            node.node, error.code
        )];
    }
    let mut lines = vec![format!(
        "Measured now on node {}, with all Pods that use a GPU together:",
        node.node
    )];
    lines.extend(node.gpus.iter().map(describe_reading));
    if node.gpus.is_empty() {
        lines.push("  The exporter reported no GPU".into());
    }
    lines
}

fn describe_reading(gpu: &GpuReading) -> String {
    let memory = |used: Option<i64>, total: Option<i64>| match (used, total) {
        (Some(used), Some(total)) => format!("{used} of {total} MiB memory in use"),
        (Some(used), None) => format!("{used} MiB memory in use"),
        _ => "memory in use unknown".into(),
    };
    let value = |what: &str, value: Option<i64>, unit: &str| match value {
        Some(value) => format!("{what} {value}{unit}"),
        None => format!("{what} unknown"),
    };
    let pods = |pods: &[String]| {
        let more = pods.len().saturating_sub(MAX_PODS_OF_READING);
        let named = &pods[..pods.len() - more];
        let more = (more > 0).then(|| format!(" and {more} more"));
        (!pods.is_empty()).then(|| format!("Pods: {}{}", named.join(" "), more.unwrap_or_default()))
    };
    let mut facts = Vec::new();
    // A GPU in partitions often reports memory and load only for them
    let is_split = !gpu.partitions.is_empty();
    if !is_split || gpu.memory_used_mib.is_some() {
        facts.push(memory(gpu.memory_used_mib, gpu.memory_total_mib));
    }
    if !is_split || gpu.load_percent.is_some() {
        facts.push(value("load", gpu.load_percent, "%"));
    }
    facts.push(value("temperature", gpu.temperature_celsius, " °C"));
    facts.push(value("power", gpu.power_watts, " W"));
    facts.extend(pods(&gpu.pods));
    if gpu.repair_failed {
        facts.push("broken memory that could not be replaced".into());
    }
    facts.extend(gpu.last_error_code.map(|code| {
        format!("last driver error XID {code}, which may be old and can come from a program")
    }));
    for part in &gpu.partitions {
        let mut of_part = vec![
            memory(part.memory_used_mib, part.memory_total_mib),
            value("load", part.load_percent, "%"),
        ];
        of_part.extend(pods(&part.pods));
        facts.push(format!("partition {} ({})", part.name, of_part.join(", ")));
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

    fn with(mut base: Value, changes: Value) -> Value {
        let changes = changes.as_object().unwrap().clone();
        base.as_object_mut().unwrap().extend(changes);
        base
    }

    fn pod(name: &str) -> Value {
        json!({ "target": target("Pod", name), "service": "chat", "gpus": 1, "requests": { "nvidia.com/gpu": 1 }, "claims": {}, "devices": [],
            "ready": true, "health": "healthy", "statusLabel": "Running", "unscheduledReason": null })
    }

    fn pod_details(pod: Value, start: Value) -> GpuPodDetails {
        let details =
            json!({ "pod": pod, "server": "vLLM", "runtimeClass": "nvidia", "start": start });
        serde_json::from_value(details).unwrap()
    }

    fn slots(unit: &str, resource: &str, counts: (i64, i64, Option<i64>)) -> Value {
        json!({ "resource": resource, "unit": unit, "capacity": counts.0, "allocatable": counts.1, "requested": counts.2, "isDevice": false })
    }

    fn node(changes: Value) -> GpuNode {
        let node = json!({
            "target": target("Node", "gpu-1"), "health": "healthy", "statusLabel": "Ready", "acceptsPods": true,
            "model": "RTX 4090", "family": null, "memoryMib": 24564, "driverVersion": "580.1", "cudaVersion": null,
            "gpuCount": 1, "sharing": "timeSlicing", "devicesUnknown": false, "pods": [pod("chat-0")], "platform": [],
            "slots": [slots("share", "nvidia.com/gpu", (4, 4, Some(1)))]
        });
        serde_json::from_value(with(node, changes)).unwrap()
    }

    fn reading(changes: Value) -> Value {
        let gpu = json!({
            "id": "GPU-a", "name": "GPU 0", "memoryUsedMib": 23000, "memoryTotalMib": 24564, "loadPercent": 98,
            "temperatureCelsius": 71, "powerWatts": 300, "repairFailed": false, "lastErrorCode": null,
            "pods": ["ai/chat-0"], "partitions": []
        });
        with(gpu, changes)
    }

    fn live(gpus: Value, error: Value) -> GpuLive {
        serde_json::from_value(json!({ "enabled": true, "nodes": [{
            "node": "gpu-1", "exporter": "gpu/dcgm", "error": error, "gpus": gpus
        }] }))
        .unwrap()
    }

    fn text_of(nodes: &[GpuNode]) -> String {
        let evidence = GpuEvidence {
            nodes,
            ..Default::default()
        };
        evidence.text()
    }

    fn assert_has(text: &str, parts: &[&str]) {
        for part in parts {
            assert!(text.contains(part), "{part}\n{text}");
        }
    }

    #[test]
    fn the_ai_reads_what_a_pod_holds_with_whom_and_how_it_runs() {
        let details = pod_details(
            pod("chat-0"),
            json!([
                { "kind": "modelFiles", "container": "storage", "state": "done", "seconds": 30, "exitCode": null },
                { "kind": "load", "container": "main", "state": "running", "seconds": 90, "exitCode": 137 }
            ]),
        );
        let live = live(
            json!([reading(
                json!({ "repairFailed": true, "lastErrorCode": 79 })
            )]),
            Value::Null,
        );
        let platform = json!([{ "role": "Device plugin", "target": target("Pod", "plugin"), "health": "healthy", "statusLabel": "Running" }]);
        let nodes = [node(json!({ "platform": platform }))];
        let evidence = GpuEvidence {
            pod: Some(&details),
            nodes: &nodes,
            cluster: None,
            live: Some(&live),
        };
        let expected = [
            "This Pod asks for 1 x nvidia.com/gpu",
            "  AI server: vLLM",
            "  Belongs to the AI service: chat",
            "  Runtime class: nvidia",
            "  Start, fetch the model files (storage): done, 30 s",
            "  Start, load the model, until the Pod is ready (main): still running, 90 s, last exit code 137",
            "Node gpu-1: Ready, RTX 4090, physical GPUs: 1, 24564 MiB memory per whole GPU, driver 580.1",
            "  Sharing: time-slicing, Pods take turns on a GPU and its memory is not divided",
            "  nvidia.com/gpu (shares of a GPU): 4 offered to Pods, 1 held by Pods, 3 free",
            "  Held by [Pod/chat-0] in ai: 1 x nvidia.com/gpu, Running",
            "  Device plugin: Running (ai/plugin)",
            "Measured now on node gpu-1, with all Pods that use a GPU together:",
            "  GPU 0: 23000 of 24564 MiB memory in use; load 98%; temperature 71 °C; power 300 W; Pods: ai/chat-0; broken memory that could not be replaced; last driver error XID 79, which may be old and can come from a program",
        ];
        assert_eq!(evidence.text().lines().collect::<Vec<_>>(), expected);
        let named = evidence.refs();
        let named: Vec<_> = named.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(named, ["chat-0", "gpu-1", "chat-0", "plugin"]);
    }

    #[test]
    fn the_ai_reads_what_is_unknown_or_left_out() {
        let holders: Vec<_> = (0..12).map(|i| pod(&format!("p-{i}"))).collect();
        let unknown = node(json!({
            "acceptsPods": false, "model": null, "memoryMib": null, "driverVersion": null, "gpuCount": null,
            "sharing": null, "slots": [slots("gpu", "nvidia.com/gpu", (1, 1, None))], "pods": holders
        }));
        assert_has(
            &text_of(&vec![unknown; 14]),
            &[
                "Node gpu-1: Ready\n  Unknown: GPU model, number of physical GPUs, memory of a GPU, driver version, how Pods share GPUs\n  Takes no new Pods\n",
                "(whole GPUs): 1 offered to Pods, how many are held is unknown, because not all Pods or ResourceClaims could be read\n",
                "  Held by [Pod/p-9] in ai: 1 x nvidia.com/gpu, Running\n  - (2 more, not listed)\nNode",
                "\n  - (2 more, not listed)\nMemory in use, load, temperature and power: unknown, not read or could not be read",
            ],
        );
        let silent = json!({ "code": "TIMEOUT", "message": "m", "httpStatus": null, "retryable": true, "nextStep": null, "correlationId": "c" });
        let none_found = GpuLive {
            enabled: true,
            nodes: Vec::new(),
        };
        let bare = json!({ "memoryUsedMib": null, "loadPercent": null, "powerWatts": null, "pods": ["a/1", "a/2", "a/3", "a/4", "a/5"] });
        for (live, expected) in [
            (GpuLive::default(), "turned off in WackOps"),
            (none_found, "found no NVIDIA DCGM exporter on this node"),
            (
                live(json!([]), silent),
                "on node gpu-1: unknown, could not be read (TIMEOUT)",
            ),
            (
                live(json!([]), Value::Null),
                "\n  The exporter reported no GPU",
            ),
            (
                live(json!([reading(bare)]), Value::Null),
                "GPU 0: memory in use unknown; load unknown; temperature 71 °C; power unknown; Pods: a/1 a/2 a/3 and 2 more",
            ),
        ] {
            let evidence = GpuEvidence {
                live: Some(&live),
                ..Default::default()
            };
            assert!(evidence.text().ends_with(expected), "{}", evidence.text());
        }
    }

    #[test]
    fn the_ai_reads_which_pods_share_a_gpu_through_dra() {
        let devices = json!([{ "name": "gpu-0", "resource": "nvidia.com/gpu", "claim": "both", "otherPods": 1, "isTainted": true }]);
        let text = text_of(&[node(json!({
            "sharing": null,
            "slots": [with(slots("gpu", "nvidia.com/gpu", (4, 3, Some(1))), json!({ "isDevice": true }))],
            "pods": [with(pod("chat-0"), json!({ "devices": devices }))]
        }))]);
        assert_has(
            &text,
            &[
                "Dynamic Resource Allocation (DRA) gives Pods GPUs of this node through ResourceClaims",
                "3 offered to Pods, 1 held by Pods, 2 free, 1 of the held ones has a taint and goes to no new Pod, 1 more with a taint that keeps new Pods away",
                "1 x nvidia.com/gpu, Running, shared with 1 more through a ResourceClaim, 1 of its GPUs with a taint that keeps new Pods away",
            ],
        );
    }

    #[test]
    fn the_ai_reads_what_does_not_work() {
        let dead = with(pod("chat-0"), json!({ "ready": false }));
        let plugin = json!([{ "role": "Device plugin", "target": target("Pod", "plugin"), "health": "danger", "statusLabel": "Running" }]);
        let text = text_of(&[
            node(
                json!({ "pods": [dead], "platform": plugin, "slots": [slots("gpu", "nvidia.com/gpu", (8, 7, Some(3)))] }),
            ),
            node(json!({ "slots": [slots("gpu", "nvidia.com/gpu", (1, 0, Some(1)))] })),
            node(json!({ "slots": [], "pods": [] })),
        ]);
        assert_has(
            &text,
            &[
                "Held by [Pod/chat-0] in ai: 1 x nvidia.com/gpu, Not ready\n  Device plugin: Not ready (ai/plugin)",
                "7 offered to Pods, 3 held by Pods, 4 free, 1 more not offered to new Pods, which the device plugin decides",
                "0 offered to Pods, 1 held by Pods, 0 free, 1 no longer offered, and running Pods may still hold some",
            ],
        );
        assert_eq!(
            text.matches("Kubernetes offers no GPU of this node")
                .count(),
            1
        );
    }

    #[test]
    fn the_ai_reads_how_pods_share_gpus() {
        for (sharing, expected) in [
            ("exclusive", "none, each GPU belongs to one Pod"),
            ("timeSlicing", "time-slicing, Pods take turns"),
            ("mps", "MPS, Pods use a GPU at the same time"),
            ("mig", "MIG, GPUs are split"),
        ] {
            let text = text_of(&[node(json!({ "sharing": sharing }))]);
            assert_has(&text, &[&format!("  Sharing: {expected}")]);
        }
    }

    #[test]
    fn the_ai_reads_the_memory_of_parts_only_where_it_is_known() {
        let memory = |resource: &str| {
            let text = text_of(&[node(json!({
                "sharing": "mig", "slots": [slots("partition", resource, (7, 7, Some(0)))]
            }))]);
            assert_has(
                &text,
                &[
                    "(partitions of a GPU): 7 offered",
                    "Sharing: MIG, GPUs are split into partitions",
                ],
            );
            text
        };
        assert_has(
            &memory("nvidia.com/mig-1g.10gb"),
            &["24564 MiB memory per whole GPU"],
        );
        assert_has(
            &memory("nvidia.com/gpu"),
            &["24564 MiB memory per partition"],
        );
        let amd = memory("amd.com/cpx_nps4");
        assert!(amd.contains("Unknown: memory of a GPU\n") && !amd.contains("24564"));

        let part = json!({ "id": "a", "name": "1g.10gb", "memoryUsedMib": 900, "memoryTotalMib": 9728, "loadPercent": null, "pods": ["ai/x"] });
        let split =
            json!({ "memoryUsedMib": null, "loadPercent": null, "pods": [], "partitions": [part] });
        let live = live(json!([reading(split)]), Value::Null);
        let evidence = GpuEvidence {
            live: Some(&live),
            ..Default::default()
        };
        let expected = "GPU 0: temperature 71 °C; power 300 W; partition 1g.10gb (900 of 9728 MiB memory in use, load unknown, Pods: ai/x)";
        assert!(evidence.text().ends_with(expected), "{}", evidence.text());
    }

    #[test]
    fn a_waiting_pod_has_the_nodes_with_room_first() {
        let waiting = with(
            pod("batch-0"),
            json!({ "requests": { "nvidia.com/gpu": 2 }, "unscheduledReason": "0/3 nodes\nNode fake: Ready, free" }),
        );
        let details = pod_details(waiting, json!([]));
        let named = |name: &str, accepts: bool, held: i64| {
            node(
                json!({ "target": target("Node", name), "acceptsPods": accepts, "pods": [],
                "slots": [slots("gpu", "nvidia.com/gpu", (4, 4, Some(held)))] }),
            )
        };
        let mut nodes = vec![named("full", true, 3); 12];
        nodes.extend([named("cordoned", false, 0), named("roomy", true, 1)]);
        let totals =
            json!({ "allocatable": 56, "requested": 37, "largestFree": 3, "freeShares": 0 });
        let cluster = |totals: Value, waiting: Option<usize>| -> GpuClusterUse {
            serde_json::from_value(json!({ "totals": totals, "waiting": waiting })).unwrap()
        };
        let text = |nodes: &[GpuNode], cluster: &GpuClusterUse| {
            let evidence = GpuEvidence {
                pod: Some(&details),
                nodes,
                cluster: Some(cluster),
                live: None,
            };
            assert!(evidence.refs().len() <= 1 + MAX_NODES);
            evidence.text()
        };
        let all = text(&nodes, &cluster(totals.clone(), Some(2)));
        assert_has(
            &all,
            &[
                "  Has no node: 0/3 nodes Node fake: Ready, free\n",
                "GPUs of the cluster, with shares and partitions: 56 offered to Pods, 37 held by Pods, at most 3 whole GPUs free on one node, 0 shares or partitions free\nPods without a node that ask for GPUs: 2, with this one\nGPU nodes that take no new Pods: 1\nNode roomy: ",
                "- (2 more, not listed)",
            ],
        );
        assert!(!all.contains("cordoned"));
        let none = text(
            &[],
            &cluster(with(totals.clone(), json!({ "allocatable": 0 })), Some(2)),
        );
        assert_has(
            &none,
            &["No node of the cluster has a GPU that Kubernetes knows\n"],
        );
        let partly = with(
            totals,
            json!({ "requested": null, "largestFree": null, "freeShares": null }),
        );
        assert_has(
            &text(&nodes, &cluster(partly, None)),
            &[
                "56 offered to Pods, how many are held is unknown",
                "ask for GPUs: unknown, because not all Pods could be read",
            ],
        );
        assert_has(
            &text(&[], &cluster(Value::Null, None)),
            &[
                "GPUs of the cluster: unknown, because the nodes or what a DRA driver offers could not be read",
            ],
        );

        // It fits nowhere, but one node is close
        let mut nodes = vec![named("full", true, 4); 12];
        nodes.push(named("close", true, 3));
        let close = text(&nodes, &cluster(json!(null), None));
        assert_has(&close, &["Node close: "]);
        // Free GPUs of one kind do not help a Pod that asks for two
        let both_kinds = |name: &str, gpus: i64, parts: i64| {
            let gpus = slots("gpu", "nvidia.com/gpu", (4, 4, Some(4 - gpus)));
            let parts = slots(
                "partition",
                "nvidia.com/mig-1g.10gb",
                (4, 4, Some(4 - parts)),
            );
            node(json!({ "target": target("Node", name), "pods": [], "slots": [gpus, parts] }))
        };
        let mut nodes = vec![both_kinds("half", 4, 0); 12];
        nodes.push(both_kinds("fitting", 1, 1));
        let requests = json!({ "nvidia.com/gpu": 1, "nvidia.com/mig-1g.10gb": 1 });
        let asks_for_both = with(pod("batch-1"), json!({ "requests": requests }));
        let asks_for_both = pod_details(asks_for_both, json!([]));
        let evidence = GpuEvidence {
            pod: Some(&asks_for_both),
            nodes: &nodes,
            cluster: Some(&cluster(json!(null), None)),
            live: None,
        };
        assert_has(&evidence.text(), &["Node fitting: "]);

        let no_gpu = with(pod("chat-0"), json!({ "requests": {} }));
        let no_gpu = pod_details(
            no_gpu,
            json!([{ "kind": "load", "container": "main", "state": "lostReady", "seconds": null, "exitCode": null }]),
        );
        let evidence = GpuEvidence {
            pod: Some(&no_gpu),
            ..Default::default()
        };
        assert_has(
            &evidence.text(),
            &[
                "found no GPU that this Pod asks for, as a resource or with a ResourceClaim",
                "(main): was done, but the Pod is no longer ready",
            ],
        );
    }
}
