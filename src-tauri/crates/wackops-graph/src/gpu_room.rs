//! Whether the Pods that a change starts will find free GPUs.

use crate::blast::plural;
use crate::dra::{is_offered, kinds_that_hide_gpus};
use crate::gpu::{Held, accepts_pods, active_pod, has_unknown_devices};
use std::collections::HashSet;
use wackops_domain::{GpuCounts, GpuFacts, HeldDevice, ResourceSummary};

/// The GPUs that new Pods need after a change. Pods are known by their uid.
#[derive(Debug, Clone, PartialEq)]
pub struct GpuNeed {
    pub(crate) per_pod: GpuCounts,
    /// The Pods ask for devices with conditions that WackOps does not evaluate.
    pub(crate) is_selective: bool,
    /// Pods that stop for good, before others start.
    pub(crate) stopped: HashSet<String>,
    /// Pods that get a new one in their place.
    pub(crate) replaced: HashSet<String>,
    /// Those of `replaced` that stop first, because an unfinished update has more Pods than wanted.
    pub(crate) surplus: HashSet<String>,
    /// All Pods that start, for replaced ones and in addition.
    pub(crate) started: usize,
    /// Pods that the scaling adds, or that are missing. An update starts them before it replaces any.
    pub(crate) added: usize,
    pub(crate) scales: bool,
    /// Maybe not all of `started` do.
    pub(crate) uncertain: bool,
    /// A new Pod must be ready before an old one stops.
    pub(crate) new_first: bool,
    pub(crate) old_runs: bool,
}

impl GpuNeed {
    /// Whether the Nodes themselves say that they have the GPUs, as with a device plugin.
    pub fn is_offered_by(&self, nodes: &[ResourceSummary]) -> bool {
        self.per_pod
            .keys()
            .all(|resource| is_offered(nodes, resource))
    }
}

/// `None` for lists that could not be read. `pods` are the ones of all namespaces. `unread_devices`
/// are the kinds of DRA objects that matter but could not be read.
pub fn gpu_warning(
    need: &GpuNeed,
    nodes: Option<&[ResourceSummary]>,
    pods: Option<&[ResourceSummary]>,
    unread_devices: &[String],
) -> Option<String> {
    let wanted = describe(&need.per_pod);
    let (Some(nodes), Some(pods)) = (nodes, pods) else {
        return Some(format!(
            "Each new Pod needs {wanted}. It is unknown if a node has that free, because WackOps could not read all Nodes and Pods."
        ));
    };
    let warning = known_warning(need, nodes, pods)?;
    // If a Pod fits on what is known, nothing else matters. Otherwise other GPUs may be free.
    let kinds = kinds_that_hide_gpus(unread_devices).join(", ");
    if !kinds.is_empty() {
        return Some(format!(
            "Each new Pod needs {wanted}. It is unknown if a node has that free, because WackOps could not read {kinds}."
        ));
    }
    if nodes.iter().any(has_unknown_devices) {
        return Some(format!(
            "Each new Pod needs {wanted}. It is unknown if a node has that free, because a Dynamic Resource Allocation (DRA) driver is just updating its list of GPUs."
        ));
    }
    if need.is_selective {
        return Some(format!(
            "New Pods may have to wait for {wanted}. They ask for certain devices through Dynamic Resource Allocation (DRA), and WackOps does not check which free devices match."
        ));
    }
    Some(warning)
}

fn known_warning(
    need: &GpuNeed,
    nodes: &[ResourceSummary],
    pods: &[ResourceSummary],
) -> Option<String> {
    let (leaving, staying): (Vec<_>, Vec<_>) =
        pods.iter().partition(|pod| pod.relations.terminating);
    if let Some(warning) = warning_among(need, nodes, &staying) {
        return Some(warning);
    }
    warning_among(need, nodes, &pods.iter().collect::<Vec<_>>())?;
    let open: HashSet<_> = nodes
        .iter()
        .filter(|n| accepts_pods(n))
        .map(|n| n.resource_ref.name.as_str())
        .collect();
    let frees_gpus = |pod: &&&ResourceSummary| {
        pod.node_name
            .as_deref()
            .is_some_and(|node| open.contains(node))
            && active_pod(pod)
                .is_some_and(|facts| facts.requests.keys().any(|r| need.per_pod.contains_key(r)))
    };
    let holders = leaving.iter().filter(frees_gpus).count();
    let new = match need.started {
        1 => "The new Pod",
        _ => "New Pods",
    };
    let old = match holders {
        1 => "a Pod that is",
        _ => "Pods that are",
    };
    let gone = need.stopped.union(&need.replaced).cloned().collect();
    let rival = rival_of(need, &Room::new(nodes, &staying, &gone), &staying, &gone);
    let rival = rival.map(|r| format!(" {r}")).unwrap_or_default();
    Some(format!(
        "{new} may have to wait for GPUs of {old} already stopping.{rival}"
    ))
}

fn warning_among(
    need: &GpuNeed,
    nodes: &[ResourceSummary],
    pods: &[&ResourceSummary],
) -> Option<String> {
    let wanted = describe(&need.per_pod);
    let gone = need.stopped.union(&need.replaced).cloned().collect();
    let after = Room::new(nodes, pods, &gone);
    let fits_after = after.pods_that_fit(&need.per_pod);
    let gone_first = need.stopped.union(&need.surplus).cloned().collect();
    let fits_now = Room::new(nodes, pods, &gone_first).pods_that_fit(&need.per_pod);
    let adds_first = need.added > 0 && !need.replaced.is_empty();
    let update_waits = need.new_first && (fits_now == 0 || (adds_first && fits_now <= need.added));

    let total = need.started;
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
            _ if update_waits && need.old_runs => {
                let room = match fits_after {
                    0 => format!("No node that accepts Pods has {wanted} free{even_after}"),
                    _ => format!("Of the new Pods, {room}"),
                };
                format!(
                    "The update will wait, and the old Pods keep running. {room}. Stopping the old ones first does not make enough room."
                )
            }
            _ if need.uncertain => format!("New Pods may have to wait: {room}."),
            (0, 1) => format!("The new Pod has to wait: {room}."),
            (0, _) => format!("The {total} new Pods have to wait: {room}."),
            _ => format!("Some new Pods have to wait: {room}."),
        });
    }

    let rival = rival_of(need, &after, pods, &gone);
    if update_waits {
        let rival = rival.map(|r| format!(" But {r}")).unwrap_or_default();
        let why = match fits_now {
            0 => format!(
                "it starts a new Pod before it stops an old one, and no node that accepts Pods has {wanted} free"
            ),
            _ => {
                let first = match need.added {
                    _ if need.scales => {
                        format!("adds {} with the old template", plural(need.added, "Pod"))
                    }
                    1 => "starts the Pod that is missing".into(),
                    count => format!("starts the {count} Pods that are missing"),
                };
                format!(
                    "it first {first}, and then starts a new Pod before it stops an old one. No node that accepts Pods then has {wanted} free"
                )
            }
        };
        return Some(format!(
            "The update will wait until a GPU is free: {why}. The old Pods keep running. To avoid this, first set maxSurge to 0 and maxUnavailable to 1, or the strategy to Recreate. The old Pod then stops before the new one is ready.{rival}"
        ));
    }
    let rival = rival.filter(|_| fits_now == 0)?;
    Some(format!(
        "The new Pod may have to wait: no node has {wanted} free until the old one stops. {rival}"
    ))
}

/// A Pod that waits for a GPU too, and fits into `after`.
fn rival_of(
    need: &GpuNeed,
    after: &Room,
    pods: &[&ResourceSummary],
    gone: &HashSet<String>,
) -> Option<String> {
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
    })?;
    let rival = &rival.resource_ref;
    let namespace = rival.namespace.as_deref().unwrap_or_default();
    Some(format!(
        "Pod {} in {namespace} also waits for a GPU and can take it first.",
        rival.name
    ))
}

/// What is free on each node that accepts Pods.
struct Room(Vec<GpuCounts>);

impl Room {
    fn new(nodes: &[ResourceSummary], pods: &[&ResourceSummary], gone: &HashSet<String>) -> Self {
        let free_on = |node: &ResourceSummary| {
            let Some(GpuFacts::Node {
                allocatable,
                devices,
                ..
            }) = &node.gpu
            else {
                return GpuCounts::new();
            };
            let mut free = allocatable.clone();
            let name = Some(node.resource_ref.name.as_str());
            let on_node = pods
                .iter()
                .filter(|p| p.node_name.as_deref() == name)
                .filter_map(|p| Some((*p, active_pod(p)?)));
            let (leaving, staying): (Vec<_>, Vec<_>) =
                on_node.partition(|(p, _)| gone.contains(&p.resource_ref.uid));
            let held = Held::by(staying.iter().copied());
            for (resource, count) in held.by_requests.iter().chain(&held.by_claims) {
                *free.entry(resource.clone()).or_default() -= count;
            }
            // The numbers of the node do not include these
            let mut seen = HashSet::new();
            let units = devices.as_ref().map(|d| &d.units);
            let is_missing = |d: &&HeldDevice| {
                d.is_gone && units.is_some_and(|units| units.contains_key(&d.resource))
            };
            for (pod, facts) in &staying {
                for device in facts.devices.iter().filter(is_missing) {
                    if seen.insert((&pod.resource_ref.namespace, &device.claim, &device.name)) {
                        *free.entry(device.resource.clone()).or_default() += 1;
                    }
                }
            }
            // No new Pod gets these after the old one stops
            let devices_left = leaving.iter().flat_map(|(_, facts)| &facts.devices);
            for device in devices_left.filter(|d| d.is_tainted && d.other_pods == 0) {
                *free.entry(device.resource.clone()).or_default() -= 1;
            }
            // Without the claims, a GPU that somebody holds would look free
            if let Some(devices) = devices.as_ref().filter(|d| d.held.is_none()) {
                free.retain(|resource, _| !devices.units.contains_key(resource));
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
