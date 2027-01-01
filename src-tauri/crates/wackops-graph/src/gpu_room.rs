//! Whether the Pods that a change starts will find free GPUs.

use crate::gpu::{accepts_pods, active_pod};
use std::collections::HashSet;
use wackops_domain::{GpuCounts, GpuFacts, ResourceSummary};

/// The GPUs that new Pods need after a change.
#[derive(Debug, Clone, PartialEq)]
pub struct GpuNeed {
    pub(crate) per_pod: GpuCounts,
    pub(crate) start: PodStart,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum PodStart {
    /// So many more Pods.
    Extra(usize),
    /// Each new Pod must be ready before an old one stops.
    BeforeOld { old_runs: bool, can_recreate: bool },
    /// Old Pods, by uid, stop first and free their GPUs.
    AfterOld(HashSet<String>),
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
    let none = HashSet::new();
    let now = Room::new(nodes, pods, &none);
    let fits_now = now.pods_that_fit(&need.per_pod);
    match &need.start {
        PodStart::Extra(count) if fits_now < *count => Some(match (fits_now, count) {
            (0, 1) => format!(
                "The new Pod needs {wanted}, and no node that accepts Pods has that free. It has to wait."
            ),
            (0, _) => format!(
                "Each of the {count} new Pods needs {wanted}, and no node that accepts Pods has that free. They have to wait."
            ),
            _ => format!(
                "Each new Pod needs {wanted}, and only {fits_now} of {count} find that free. The others have to wait."
            ),
        }),
        PodStart::BeforeOld {
            old_runs,
            can_recreate,
        } if fits_now == 0 => Some(format!(
            "The update will wait until a GPU is free: it starts a new Pod before it stops an old one, and no node that accepts Pods has {wanted} free.{} To avoid this, first set maxSurge to 0 and maxUnavailable to 1{}. The old Pod then stops before the new one is ready.",
            if *old_runs {
                " The old Pods keep running."
            } else {
                ""
            },
            if *can_recreate {
                ", or the strategy to Recreate"
            } else {
                ""
            }
        )),
        PodStart::AfterOld(old) if fits_now == 0 => {
            let after = Room::new(nodes, pods, old);
            if after.pods_that_fit(&need.per_pod) == 0 {
                return Some(format!(
                    "The new Pod may not start again: it needs {wanted}, and no node that accepts Pods has that free, even after the old one stops."
                ));
            }
            let rival = pods.iter().find(|pod| {
                let waits = active_pod(pod).is_some_and(|facts| {
                    !facts.held_back
                        && facts.requests.keys().any(|r| need.per_pod.contains_key(r))
                        && after.pods_that_fit(&facts.requests) > 0
                });
                let uid = &pod.resource_ref.uid;
                waits && pod.node_name.is_none() && !pod.relations.terminating && !old.contains(uid)
            })?;
            let rival = &rival.resource_ref;
            Some(format!(
                "The new Pod may have to wait: no other GPU is free, and Pod {} in {} also waits for one. It can take the GPU first.",
                rival.name,
                rival.namespace.as_deref().unwrap_or_default()
            ))
        }
        _ => None,
    }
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
