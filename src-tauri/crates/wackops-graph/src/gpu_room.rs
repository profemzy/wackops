//! Whether the Pods that a change starts will find free GPUs.

use crate::gpu::{accepts_pods, active_pod};
use std::collections::HashSet;
use wackops_domain::{GpuCounts, GpuFacts, ResourceSummary};

/// The GPUs that new Pods need after a change. Pods are known by their uid.
#[derive(Debug, Clone, PartialEq)]
pub struct GpuNeed {
    pub(crate) per_pod: GpuCounts,
    /// Pods that stop for good, before others start.
    pub(crate) stopped: HashSet<String>,
    /// Pods that get a new one in their place.
    pub(crate) replaced: HashSet<String>,
    /// New Pods in addition to those.
    pub(crate) extra: usize,
    /// A new Pod must be ready before an old one stops.
    pub(crate) new_first: bool,
    pub(crate) old_runs: bool,
}

/// `None` for lists that could not be read. `pods` are the ones of all namespaces.
pub fn gpu_warning(
    need: &GpuNeed,
    nodes: Option<&[ResourceSummary]>,
    pods: Option<&[ResourceSummary]>,
) -> Option<String> {
    let wanted = describe(&need.per_pod);
    let (Some(nodes), Some(pods)) = (nodes, pods) else {
        return Some(format!(
            "Each new Pod needs {wanted}. It is unknown if a node has that free, because WackOps could not read all Nodes and Pods."
        ));
    };
    let gone = need.stopped.union(&need.replaced).cloned().collect();
    let after = Room::new(nodes, pods, &gone);
    let fits_after = after.pods_that_fit(&need.per_pod);
    let is_full_now = Room::new(nodes, pods, &need.stopped).pods_that_fit(&need.per_pod) == 0;
    let update_waits = need.new_first && is_full_now;

    let total = need.replaced.len() + need.extra;
    if fits_after < total {
        let even_after = match need.replaced.len() {
            _ if !need.old_runs => "",
            1 => ", even after the old Pod stops",
            _ => ", even after the old Pods stop",
        };
        let room = match fits_after {
            0 => format!("no node that accepts Pods has {wanted} free{even_after}"),
            _ => format!("only {fits_after} of {total} find {wanted} free{even_after}"),
        };
        return Some(match (fits_after, total) {
            _ if update_waits && need.old_runs => format!(
                "The update will wait, and the old Pods keep running. Of the new Pods, {room}. Stopping the old ones first does not make enough room."
            ),
            (0, 1) => format!("The new Pod has to wait: {room}."),
            (0, _) => format!("The {total} new Pods have to wait: {room}."),
            _ => format!("Some new Pods have to wait: {room}."),
        });
    }

    let rival = pods.iter().find(|pod| {
        let waits = active_pod(pod).is_some_and(|facts| {
            !facts.held_back
                && facts.requests.keys().any(|r| need.per_pod.contains_key(r))
                && after.pods_that_fit(&facts.requests) > 0
        });
        waits
            && pod.node_name.is_none()
            && !pod.relations.terminating
            && !gone.contains(&pod.resource_ref.uid)
    });
    let rival = rival.map(|pod| {
        let pod = &pod.resource_ref;
        let namespace = pod.namespace.as_deref().unwrap_or_default();
        format!(
            "Pod {} in {namespace} also waits for a GPU and can take it first.",
            pod.name
        )
    });
    if update_waits {
        let rival = rival.map(|r| format!(" But {r}")).unwrap_or_default();
        return Some(format!(
            "The update will wait until a GPU is free: it starts a new Pod before it stops an old one, and no node that accepts Pods has {wanted} free. The old Pods keep running. To avoid this, first set maxSurge to 0 and maxUnavailable to 1, or the strategy to Recreate. The old Pod then stops before the new one is ready.{rival}"
        ));
    }
    let rival = rival.filter(|_| is_full_now)?;
    Some(format!(
        "The new Pod may have to wait: no node has {wanted} free until the old one stops. {rival}"
    ))
}

/// What is free on each node that accepts Pods.
struct Room(Vec<GpuCounts>);

impl Room {
    fn new(nodes: &[ResourceSummary], pods: &[ResourceSummary], gone: &HashSet<String>) -> Self {
        let free_on = |node: &ResourceSummary| {
            let Some(GpuFacts::Node { allocatable, .. }) = &node.gpu else {
                return GpuCounts::new();
            };
            let mut free = allocatable.clone();
            let name = Some(node.resource_ref.name.as_str());
            let on_node = pods.iter().filter(|p| p.node_name.as_deref() == name);
            for facts in on_node
                .filter(|p| !gone.contains(&p.resource_ref.uid))
                .filter_map(active_pod)
            {
                for (resource, count) in &facts.requests {
                    *free.entry(resource.clone()).or_default() -= count;
                }
            }
            free
        };
        Self(
            nodes
                .iter()
                .filter(|n| accepts_pods(n))
                .map(free_on)
                .collect(),
        )
    }

    fn pods_that_fit(&self, per_pod: &GpuCounts) -> usize {
        let on_node = |free: &GpuCounts| {
            let each = per_pod.iter().filter(|(_, wanted)| **wanted > 0);
            let fits = each
                .map(|(resource, wanted)| free.get(resource).copied().unwrap_or(0).max(0) / wanted);
            fits.min().unwrap_or(0) as usize
        };
        self.0.iter().map(on_node).sum()
    }
}

pub(crate) fn describe(requests: &GpuCounts) -> String {
    let each = requests
        .iter()
        .map(|(name, count)| format!("{count} x {name}"));
    each.collect::<Vec<_>>().join(" and ")
}
