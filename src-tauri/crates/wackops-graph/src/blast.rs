//! Works out what else a change affects, only from fields of the objects.

use crate::api_group;
use crate::gpu::active_pod;
use crate::gpu_room::{GpuNeed, PodStart};
use std::collections::{BTreeMap, HashMap, HashSet};
use wackops_domain::{
    AffectedObject, BlastRadius, GpuCounts, GpuFacts, HealthStatus, OwnerRefSummary, ResourceRef,
    ResourceSummary, Rollout, UseKind,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    Delete,
    /// A Deployment, StatefulSet, DaemonSet or ReplicaSet gets other Pods.
    Pods {
        scale_to: Option<i32>,
        template: Template,
    },
    /// The object stays, with other content.
    Edit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Template {
    Same,
    Changed,
    /// It is not certain that the Pods are replaced.
    MayChange,
}

type Object = ResourceSummary;

/// The kinds of which it is known who depends on them, if they are deleted.
const KNOWN_KINDS: [&str; 19] = [
    "Pod",
    "Node",
    "Namespace",
    "CustomResourceDefinition",
    "Deployment",
    "ReplicaSet",
    "StatefulSet",
    "DaemonSet",
    "Job",
    "CronJob",
    "Service",
    "Ingress",
    "HTTPRoute",
    "GRPCRoute",
    "HorizontalPodAutoscaler",
    "ConfigMap",
    "Secret",
    "PersistentVolumeClaim",
    "ServiceAccount",
];

pub fn blast_radius(target: &ResourceRef, change: Change, all: &[Object]) -> BlastRadius {
    let mut radius = Radius::new(target, change, all);
    if change == Change::Delete {
        let owned_by_node = radius.manager().is_some_and(|owner| owner.kind == "Node");
        if target.kind == "Pod" && owned_by_node {
            radius.fact("The kubelet manages this Pod, so it keeps running.");
            return radius.result;
        }
    }
    radius.add_general_facts();
    radius.add_deleted();
    radius.add_users();
    let pods = radius.add_pods();
    radius.add_services(&pods);
    radius.add_scaling();
    if change == Change::Edit && target.kind != "CronJob" {
        let owned = radius.owned.clone().into_iter();
        // Nothing changes a running Pod
        for object in owned.filter(|o| o.resource_ref.kind != "Pod") {
            radius.add(
                object,
                "Is created from this object, so it can change too.",
                false,
            );
        }
    }
    radius.result
}

/// The GPUs that new Pods need after the change, if it starts any that use GPUs.
pub fn gpu_need(target: &ResourceRef, change: Change, all: &[Object]) -> Option<GpuNeed> {
    let mut radius = Radius::new(target, change, all);
    let pods = radius.add_pods();
    let requests_of = |pod: &Object| {
        let requests = &active_pod(pod)?.requests;
        (!requests.is_empty()).then(|| requests.clone())
    };
    let old = match change {
        // A node takes its GPUs with it
        Change::Delete if radius.pods_come_back() && !radius.is_core("Node") => pods.stopped,
        Change::Pods {
            template: Template::Changed,
            ..
        } => pods.replaced,
        _ => Vec::new(),
    };
    if let Some(per_pod) = old.iter().copied().find_map(requests_of) {
        let new_first =
            change != Change::Delete && radius.root.is_some_and(|r| r.relations.starts_new_first);
        let start = if new_first {
            PodStart::BeforeOld {
                old_runs: old.iter().any(|p| p.node_name.is_some()),
                can_recreate: target.kind == "Deployment",
            }
        } else {
            PodStart::AfterOld(old.iter().map(|p| uid_of(p).to_string()).collect())
        };
        return Some(GpuNeed { per_pod, start });
    }
    let Change::Pods {
        scale_to: Some(wanted),
        ..
    } = change
    else {
        return None;
    };
    let current: Vec<_> = radius.owned.iter().filter(|o| is_running(o)).collect();
    let extra = (wanted.max(0) as usize).saturating_sub(current.len());
    let per_pod = current.into_iter().find_map(|pod| requests_of(pod))?;
    (extra > 0).then_some(GpuNeed {
        per_pod,
        start: PodStart::Extra(extra),
    })
}

/// What happens to the running Pods.
#[derive(Default)]
struct PodChanges<'a> {
    stopped: Vec<&'a Object>,
    replaced: Vec<&'a Object>,
    /// All replaced Pods stop before new ones start.
    with_gap: bool,
    /// Maybe not all of `replaced` are.
    uncertain: bool,
}

struct Radius<'a> {
    target: &'a ResourceRef,
    change: Change,
    all: &'a [Object],
    by_uid: HashMap<&'a str, &'a Object>,
    root: Option<&'a Object>,
    /// Everything that exists because of the target.
    owned: Vec<&'a Object>,
    added: HashSet<&'a str>,
    deleted: HashSet<&'a str>,
    result: BlastRadius,
}

impl<'a> Radius<'a> {
    fn new(target: &'a ResourceRef, change: Change, all: &'a [Object]) -> Self {
        let root = all.iter().find(|r| same_object(&r.resource_ref, target));
        let uid = root.map_or(target.uid.as_str(), uid_of);
        Self {
            target,
            change,
            all,
            by_uid: all.iter().map(|r| (uid_of(r), r)).collect(),
            root,
            owned: owned_by(uid, all),
            added: HashSet::from([uid]),
            deleted: HashSet::new(),
            result: BlastRadius::default(),
        }
    }

    fn fact(&mut self, fact: impl Into<String>) {
        self.result.facts.push(fact.into());
    }

    /// Keeps the first effect of an object.
    fn add(&mut self, object: &'a Object, effect: impl Into<String>, is_loss: bool) {
        if self.added.insert(uid_of(object)) {
            self.result.affected.push(AffectedObject {
                resource: object.resource_ref.clone(),
                effect: effect.into(),
                is_loss,
            });
        }
    }

    fn is_core(&self, kind: &str) -> bool {
        self.target.kind == kind && api_group(&self.target.api_version).is_empty()
    }

    /// The object that created the target and keeps it in its state.
    fn manager(&self) -> Option<&'a OwnerRefSummary> {
        self.root.and_then(controller_of)
    }

    /// New Pods take the place of the ones that the change stops.
    fn pods_come_back(&self) -> bool {
        self.is_core("Node")
            || (matches!(self.target.kind.as_str(), "Pod" | "ReplicaSet")
                && self.manager().is_some())
    }

    fn add_general_facts(&mut self) {
        let kind = &self.target.kind;
        if let Some(owner) = self.manager() {
            let effect = match (self.change, owner.kind.as_str()) {
                (Change::Delete, "CronJob") => Some("can still create new Jobs"),
                (_, "CronJob") => None,
                (Change::Delete, _) => Some("can create it again"),
                _ => Some("manages this object and can undo the change"),
            };
            if let Some(effect) = effect {
                self.fact(format!("{} {} {effect}.", owner.kind, owner.name));
            }
        }
        match (self.change, kind.as_str()) {
            (Change::Delete, "Namespace") => {
                self.fact(
                    "Deletes everything in this namespace, also objects that are not listed here.",
                );
            }
            (Change::Delete, "CustomResourceDefinition") => {
                self.fact("Deletes all objects of this kind in every namespace.");
            }
            (Change::Delete, "PersistentVolumeClaim") => {
                self.fact("Its data is lost too if the volume has the reclaim policy Delete.");
            }
            (Change::Delete, kind) if !KNOWN_KINDS.contains(&kind) => self.fact(format!(
                "WackOps does not know what else uses this {kind}, only what was created from it."
            )),
            (Change::Edit, "CronJob") => self.fact("Only new Jobs use the change."),
            (Change::Edit, "ConfigMap" | "Secret") => {}
            (Change::Edit, _) => {
                self.fact("WackOps does not know what this edit does to other objects.");
            }
            _ => {}
        }
    }

    fn add_deleted(&mut self) {
        if self.change != Change::Delete || self.is_core("Node") {
            return;
        }
        let name = Some(self.target.name.as_str());
        let in_namespace = self.is_core("Namespace");
        let inside = self.all.iter().filter(|r| {
            in_namespace && r.resource_ref.namespace.as_deref() == name && !is_old_revision(r)
        });
        for object in self.owned.clone().into_iter().chain(inside) {
            self.deleted.insert(uid_of(object));
            self.add(object, "Is deleted too.", true);
        }
    }

    /// Workloads and Ingresses that use a ConfigMap, Secret, volume claim or ServiceAccount.
    fn add_users(&mut self) {
        let known = [
            "ConfigMap",
            "Secret",
            "PersistentVolumeClaim",
            "ServiceAccount",
        ];
        if !known.iter().any(|kind| self.is_core(kind)) {
            return;
        }
        let mut users: BTreeMap<&str, Vec<UseKind>> = BTreeMap::new();
        for object in self.all {
            let ended = match object.resource_ref.kind.as_str() {
                "Pod" => !is_running(object),
                "Job" => matches!(object.status_label.as_str(), "Complete" | "Failed"),
                _ => is_old_revision(object),
            };
            if ended || object.resource_ref.namespace != self.target.namespace {
                continue;
            }
            let uses = object.relations.uses.iter();
            let uses: Vec<_> = uses
                .filter(|u| u.kind == self.target.kind && u.name == self.target.name)
                .map(|u| u.how)
                .collect();
            if !uses.is_empty() {
                let workload = self.workload_of(object);
                users.entry(uid_of(workload)).or_default().extend(uses);
            }
        }
        for (uid, uses) in users {
            let Some(user) = self.by_uid.get(uid).copied() else {
                continue;
            };
            let (effect, is_loss) = self.effect_on_user(user, &uses);
            self.add(user, effect, is_loss);
        }
    }

    fn effect_on_user(&self, user: &Object, uses: &[UseKind]) -> (&'static str, bool) {
        let deleted = self.change == Change::Delete;
        let at_start = uses.contains(&UseKind::AtStart);
        let mounted = uses.contains(&UseKind::Mounted);
        match self.target.kind.as_str() {
            _ if user.resource_ref.kind == "Ingress" && deleted => {
                ("Uses it for TLS, so it can lose its certificate.", true)
            }
            _ if user.resource_ref.kind == "Ingress" => ("Uses it for TLS.", false),
            "PersistentVolumeClaim" if deleted => (
                "Uses it. The claim stays until no Pod uses it, and new Pods cannot start without it.",
                true,
            ),
            _ if deleted => (
                "Uses it. Running Pods stay, but new ones may not start.",
                true,
            ),
            "ConfigMap" | "Secret" if at_start && mounted => (
                "Reads values at the start, which stay the same until a restart, and mounts files, which change without one.",
                false,
            ),
            "ConfigMap" | "Secret" if at_start => (
                "Reads it at the start, so running Pods keep the old values until a restart.",
                false,
            ),
            "ConfigMap" | "Secret" if mounted => (
                "Mounts it. The files change without a restart, except for subPath mounts.",
                false,
            ),
            _ => ("Uses it.", false),
        }
    }

    /// The outermost owner that was read, or the object itself.
    fn workload_of(&self, object: &'a Object) -> &'a Object {
        let mut top = object;
        // Owners are never nested this deep, unless they form a circle
        for _ in 0..8 {
            let mut owners = top.owner_refs.iter().filter(|o| o.kind != "Node");
            match owners.find_map(|o| self.by_uid.get(o.uid.as_str())) {
                Some(owner) => top = owner,
                None => break,
            }
        }
        top
    }

    fn add_pods(&mut self) -> PodChanges<'a> {
        let owned_pods = || self.owned.iter().copied().filter(|o| is_running(o));
        let all_pods = || self.all.iter().filter(|o| is_running(o));
        let name = Some(self.target.name.as_str());
        let pods: Vec<&Object> = match (self.change, self.target.kind.as_str()) {
            (Change::Edit, _) => return PodChanges::default(),
            (Change::Delete, "Pod") => all_pods()
                .filter(|p| same_object(&p.resource_ref, self.target))
                .collect(),
            (Change::Delete, "Node") => all_pods()
                .filter(|p| p.node_name.as_deref() == name)
                .collect(),
            (Change::Delete, "Namespace") => all_pods()
                .filter(|p| p.resource_ref.namespace.as_deref() == name)
                .collect(),
            _ => owned_pods().collect(),
        };
        let count = pods.len();
        let mut changes = PodChanges::default();
        let mut kept = Vec::new();
        match self.change {
            Change::Pods {
                scale_to: Some(wanted),
                ..
            } => {
                (kept, changes.stopped) = self.split_for_scaling(pods, wanted.max(0));
            }
            Change::Pods { .. } => kept = pods,
            _ => changes.stopped = pods,
        }

        let stopped = changes.stopped.len();
        if stopped > 0 && stopped < count {
            self.fact(format!("Stops {stopped} of {}.", plural(count, "Pod")));
        } else if stopped > 0 {
            self.fact(format!("Stops {}.", plural(count, "Pod")));
        }
        self.add_gpus(&changes.stopped);
        // A Deployment does not tell in advance which of its Pods it stops
        if stopped == count || self.target.kind == "StatefulSet" {
            for pod in changes.stopped.clone() {
                let owner = controller_of(pod).map(|o| o.kind.as_str());
                let effect = match (self.target.kind.as_str(), owner) {
                    ("Node", None) => "Is lost, because no controller starts it again.",
                    ("Node", Some(kind)) if kind != "DaemonSet" => {
                        "Stops. Its controller can start it on another node."
                    }
                    _ => "Stops.",
                };
                self.add(pod, effect, true);
            }
        }
        if let Change::Pods { template, .. } = self.change
            && template != Template::Same
            && !kept.is_empty()
        {
            self.replace(&mut changes, kept, template);
        }
        changes
    }

    /// The Pods that stay and the ones that stop.
    fn split_for_scaling(
        &self,
        mut pods: Vec<&'a Object>,
        wanted: i32,
    ) -> (Vec<&'a Object>, Vec<&'a Object>) {
        if self.target.kind == "StatefulSet" {
            let first = self.root.map_or(0, |root| root.relations.first_ordinal);
            let end = first + i64::from(wanted);
            return pods
                .into_iter()
                .partition(|p| ordinal(p).is_none_or(|n| n < end));
        }
        // A ReplicaSet first stops Pods without a node, then the ones that are not ready
        pods.sort_by_key(|p| (p.node_name.is_none(), !is_ready(p)));
        let stopped = pods.split_off(pods.len().min(wanted as usize));
        (pods, stopped)
    }

    fn replace(&mut self, changes: &mut PodChanges<'a>, pods: Vec<&'a Object>, template: Template) {
        let count = plural(pods.len(), "Pod");
        let rollout = self.root.map(|root| root.relations.rollout);
        changes.uncertain =
            template == Template::MayChange || matches!(rollout, None | Some(Rollout::Partial));
        match rollout {
            Some(Rollout::Paused) if template == Template::Changed => {
                self.fact("Its rollout is paused, so running Pods stay until it is resumed.");
                return;
            }
            Some(Rollout::OnDelete) if template == Template::Changed => {
                self.fact("Its update strategy is OnDelete, so running Pods stay until someone deletes them.");
                return;
            }
            _ if changes.uncertain => self.fact(format!("Can replace up to {count}.")),
            Some(Rollout::Recreate) => {
                changes.with_gap = true;
                self.fact(format!("Stops {count} before it starts new ones."));
            }
            _ => self.fact(format!("Replaces {count}.")),
        }
        changes.replaced = pods;
    }

    fn add_gpus(&mut self, stopped: &[&Object]) {
        let mut gpus = GpuCounts::new();
        for pod in stopped.iter().filter(|p| p.node_name.is_some()) {
            if let Some(GpuFacts::Pod(facts)) = &pod.gpu {
                for (resource, count) in &facts.requests {
                    *gpus.entry(resource.clone()).or_default() += count;
                }
            }
        }
        let gpus: Vec<_> = gpus.iter().map(|(r, n)| format!("{n} x {r}")).collect();
        let gpus = gpus.join(", ");
        if gpus.is_empty() {
        } else if self.is_core("Node") {
            self.fact(format!("Interrupts Pods that use {gpus}."));
        } else if !self.pods_come_back() {
            self.fact(format!("Frees {gpus}."));
        }
    }

    /// Services that the Pods answer for, and the routes that lead to them.
    fn add_services(&mut self, pods: &PodChanges<'a>) {
        let uids = |pods: &[&'a Object]| pods.iter().map(|p| uid_of(p)).collect::<HashSet<_>>();
        let (stopped, replaced) = (uids(&pods.stopped), uids(&pods.replaced));
        for service in self.all.iter().filter(|r| r.resource_ref.kind == "Service") {
            let is_target = same_object(&service.resource_ref, self.target);
            let change = if self.deleted.contains(uid_of(service)) {
                Some(("is deleted".to_string(), true))
            } else if is_target {
                match self.change {
                    Change::Delete => Some(("is deleted".to_string(), true)),
                    _ => Some(("changes".to_string(), false)),
                }
            } else {
                self.effect_on_service(service, &stopped, &replaced, pods)
            };
            let Some((effect, is_loss)) = change else {
                continue;
            };
            self.add(service, sentence(&effect), is_loss);
            let name = &service.resource_ref.name;
            for route in self.all.iter().filter(|r| leads_to(r, service)) {
                self.add(
                    route,
                    format!("Leads to Service {name}, which {effect}."),
                    is_loss,
                );
            }
        }
        let is_route = self.root.filter(|root| !root.ingress_backends.is_empty());
        if let (Change::Delete, Some(route)) = (self.change, is_route) {
            let is_service = |r: &&Object| r.resource_ref.kind == "Service" && leads_to(route, r);
            for service in self.all.iter().filter(is_service) {
                let effect = format!("Is no longer reached through this {}.", self.target.kind);
                self.add(service, effect, true);
            }
        }
    }

    fn effect_on_service(
        &self,
        service: &Object,
        stopped: &HashSet<&str>,
        replaced: &HashSet<&str>,
        pods: &PodChanges<'_>,
    ) -> Option<(String, bool)> {
        let selected: Vec<_> = self.all.iter().filter(|p| selects(service, p)).collect();
        let hit = |p: &&&Object| stopped.contains(uid_of(p)) || replaced.contains(uid_of(p));
        if !selected.iter().any(|p| hit(&p)) {
            return None;
        }
        let ready: Vec<_> = selected.into_iter().filter(|p| is_ready(p)).collect();
        let count = ready.len();
        if count == 0 {
            return Some((
                "selects these Pods, but none of its Pods is ready".into(),
                false,
            ));
        }
        let left: Vec<_> = ready
            .iter()
            .filter(|p| !stopped.contains(uid_of(p)))
            .collect();
        let renewed = left.iter().filter(|p| replaced.contains(uid_of(p))).count();
        let all_renewed = renewed == left.len();
        Some(if left.is_empty() && self.pods_come_back() {
            ("can have no ready Pods until new ones start".into(), true)
        } else if left.is_empty() {
            ("has no ready Pods left".into(), true)
        } else if all_renewed && pods.with_gap {
            ("has no ready Pods until new ones are ready".into(), true)
        } else if all_renewed && left.len() == 1 {
            (
                "can be interrupted, because its only ready Pod is replaced".into(),
                true,
            )
        } else if left.len() < count {
            (format!("keeps {} of {count} ready Pods", left.len()), false)
        } else if renewed == 0 {
            return None;
        } else if pods.uncertain {
            (
                format!("can get new Pods for up to {renewed} of its {count} ready ones"),
                false,
            )
        } else {
            (
                format!("gets new Pods for {renewed} of its {count} ready ones"),
                false,
            )
        })
    }

    fn add_scaling(&mut self) {
        let scales = |scaler: &Object, object: &ResourceRef| {
            let target = scaler.relations.scale_target.as_ref();
            scaler.resource_ref.namespace == object.namespace
                && target.is_some_and(|(kind, name)| *kind == object.kind && *name == object.name)
        };
        if let Some(scaler) = self.root.filter(|r| r.relations.scale_target.is_some()) {
            let effect = match self.change {
                Change::Delete => "Is no longer scaled automatically.",
                _ => "Can get another number of Pods.",
            };
            for object in self.all.iter().filter(|r| scales(scaler, &r.resource_ref)) {
                self.add(object, effect, false);
            }
        }
        let effect = match self.change {
            Change::Delete => "Has nothing left to scale.",
            Change::Pods {
                scale_to: Some(..=0),
                ..
            } => "Stops scaling this object while it is set to 0.",
            Change::Pods {
                scale_to: Some(_), ..
            } => "Sets the number of Pods itself, so it can undo this change.",
            _ => return,
        };
        for scaler in self.all.iter().filter(|r| scales(r, self.target)) {
            self.add(scaler, effect, false);
        }
    }
}

/// The owner that created the object and keeps it in its state.
fn controller_of(object: &Object) -> Option<&OwnerRefSummary> {
    let uid = object.relations.controller.as_ref()?;
    object.owner_refs.iter().find(|owner| owner.uid == *uid)
}

fn uid_of(object: &Object) -> &str {
    &object.resource_ref.uid
}

fn same_object(a: &ResourceRef, b: &ResourceRef) -> bool {
    a.kind == b.kind
        && api_group(&a.api_version) == api_group(&b.api_version)
        && a.namespace == b.namespace
        && a.name == b.name
}

/// Everything that only exists because of the object `uid`, directly or through other objects.
fn owned_by<'a>(uid: &str, all: &'a [Object]) -> Vec<&'a Object> {
    let mut children: HashMap<&str, Vec<&Object>> = HashMap::new();
    for object in all.iter().filter(|o| !is_old_revision(o)) {
        for owner in &object.owner_refs {
            children.entry(owner.uid.as_str()).or_default().push(object);
        }
    }
    let mut seen = HashSet::from([uid]);
    let mut queue = vec![uid];
    let mut found = Vec::new();
    while let Some(next) = queue.pop() {
        for child in children.get(next).into_iter().flatten() {
            // Another owner keeps it alive
            let only_here = child
                .owner_refs
                .iter()
                .all(|o| seen.contains(o.uid.as_str()));
            if only_here && seen.insert(uid_of(child)) {
                queue.push(uid_of(child));
                found.push(*child);
            }
        }
    }
    found
}

/// A Deployment keeps an empty ReplicaSet for each of its older versions.
fn is_old_revision(object: &Object) -> bool {
    object.resource_ref.kind == "ReplicaSet"
        && object.replicas_desired == Some(0)
        && !object.owner_refs.is_empty()
}

/// A Pod that did not end and is not stopping. The kubelet runs the Pods that a Node owns, and
/// changes in the cluster do not stop them.
fn is_running(object: &Object) -> bool {
    object.resource_ref.kind == "Pod"
        && !object.relations.terminating
        && object.owner_refs.iter().all(|o| o.kind != "Node")
        && match &object.gpu {
            Some(GpuFacts::Pod(facts)) => !facts.finished,
            _ => !matches!(object.status_label.as_str(), "Succeeded" | "Failed"),
        }
}

fn is_ready(pod: &Object) -> bool {
    match &pod.gpu {
        Some(GpuFacts::Pod(facts)) => facts.ready,
        _ => pod.health == HealthStatus::Healthy,
    }
}

/// The number at the end of the name of a Pod of a StatefulSet.
fn ordinal(pod: &Object) -> Option<i64> {
    pod.resource_ref.name.rsplit_once('-')?.1.parse().ok()
}

fn selects(service: &Object, pod: &Object) -> bool {
    pod.resource_ref.kind == "Pod"
        && !pod.relations.terminating
        && pod.resource_ref.namespace == service.resource_ref.namespace
        && !service.selector.is_empty()
        && service
            .selector
            .iter()
            .all(|(k, v)| pod.labels.get(k) == Some(v))
}

fn leads_to(route: &Object, service: &Object) -> bool {
    let service = &service.resource_ref;
    let same_namespace = route.resource_ref.namespace == service.namespace;
    let namespace = service.namespace.as_deref().unwrap_or_default();
    let full_name = format!("{namespace}/{}", service.name);
    let mut backends = route.ingress_backends.iter();
    backends.any(|b| *b == full_name || (same_namespace && *b == service.name))
}

fn plural(count: usize, what: &str) -> String {
    format!("{count} {what}{}", if count == 1 { "" } else { "s" })
}

fn sentence(text: &str) -> String {
    let mut chars = text.chars();
    let first = chars.next().map(|c| c.to_ascii_uppercase());
    first.into_iter().chain(chars).collect::<String>() + "."
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gpu_warning;
    use crate::tests::make_resource;
    use wackops_domain::{PodGpuFacts, Use};

    const RESTART: Change = Change::Pods {
        scale_to: None,
        template: Template::Changed,
    };

    fn scale(to: i32) -> Change {
        Change::Pods {
            scale_to: Some(to),
            template: Template::Same,
        }
    }

    fn object(kind: &str, name: &str) -> Object {
        let mut object = make_resource(kind, Some("shop"), name, &format!("{kind}-{name}"));
        object.resource_ref.api_version = match kind {
            "Deployment" | "ReplicaSet" | "StatefulSet" | "DaemonSet" => "apps/v1",
            "Job" | "CronJob" => "batch/v1",
            "Ingress" => "networking.k8s.io/v1",
            "HorizontalPodAutoscaler" => "autoscaling/v2",
            "Widget" => "example.com/v1",
            _ => "v1",
        }
        .into();
        object
    }

    fn owned(mut object: Object, by: &Object) -> Object {
        object.relations.controller = Some(by.resource_ref.uid.clone());
        object.owner_refs.push(OwnerRefSummary {
            api_version: by.resource_ref.api_version.clone(),
            kind: by.resource_ref.kind.clone(),
            name: by.resource_ref.name.clone(),
            uid: by.resource_ref.uid.clone(),
        });
        object
    }

    /// A ready Pod with one GPU on node `n1` that the Service `web` selects.
    fn pod(name: &str) -> Object {
        let mut pod = object("Pod", name);
        pod.labels = [("app".to_string(), "api".to_string())].into();
        pod.node_name = Some("n1".into());
        pod.gpu = Some(GpuFacts::Pod(PodGpuFacts {
            requests: [("nvidia.com/gpu".to_string(), 1)].into(),
            ready: true,
            ..Default::default()
        }));
        pod
    }

    fn not_ready(mut pod: Object) -> Object {
        if let Some(GpuFacts::Pod(facts)) = &mut pod.gpu {
            facts.ready = false;
        }
        pod
    }

    fn using(mut object: Object, kind: &str, name: &str, how: UseKind) -> Object {
        let (kind, name) = (kind.into(), name.into());
        object.relations.uses.push(Use { kind, name, how });
        object
    }

    /// Service `web` and Ingress `shop` in front of Pods.
    fn front() -> [Object; 2] {
        let mut service = object("Service", "web");
        service.selector = [("app".to_string(), "api".to_string())].into();
        let mut ingress = object("Ingress", "shop");
        ingress.ingress_backends = vec!["web".into()];
        [service, ingress]
    }

    /// Deployment `api` with these Pods behind `front`.
    fn shop(pods: Vec<Object>) -> Vec<Object> {
        let deployment = object("Deployment", "api");
        let set = owned(object("ReplicaSet", "api-1"), &deployment);
        let pods = pods.into_iter().map(|p| owned(p, &set));
        let mut all: Vec<_> = pods.chain(front()).collect();
        all.extend([deployment, set]);
        all
    }

    fn two_pods() -> Vec<Object> {
        shop(vec![pod("a"), pod("b")])
    }

    fn find<'a>(all: &'a mut [Object], kind: &str) -> &'a mut Object {
        let mut all = all.iter_mut();
        all.find(|r| r.resource_ref.kind == kind).unwrap()
    }

    /// The facts, and `kind/name: effect` of each affected object with `!` for a loss.
    fn run(all: &[Object], kind: &str, name: &str, change: Change) -> (Vec<String>, Vec<String>) {
        let mut target = object(kind, name).resource_ref;
        if matches!(kind, "Node" | "Namespace") {
            target.namespace = None;
        }
        let radius = blast_radius(&target, change, all);
        let line = |a: &AffectedObject| {
            let mark = if a.is_loss { "!" } else { "" };
            format!(
                "{mark}{}/{}: {}",
                a.resource.kind, a.resource.name, a.effect
            )
        };
        (radius.facts, radius.affected.iter().map(line).collect())
    }

    fn effect_on(lines: &[String], object: &str) -> String {
        let found = lines.iter().find_map(|l| {
            let line = l.trim_start_matches('!');
            line.strip_prefix(object)?.strip_prefix(": ")
        });
        found.unwrap_or("none").to_string()
    }

    #[test]
    fn follows_a_deleted_workload_to_its_routes() {
        let mut all = two_pods();
        let mut old = owned(object("ReplicaSet", "api-0"), find(&mut all, "Deployment"));
        old.replicas_desired = Some(0);
        let mut scaler = object("HorizontalPodAutoscaler", "api");
        scaler.relations.scale_target = Some(("Deployment".into(), "api".into()));
        all.extend([old, scaler]);
        let (facts, effects) = run(&all, "Deployment", "api", Change::Delete);
        assert_eq!(facts, ["Stops 2 Pods.", "Frees 2 x nvidia.com/gpu."]);
        assert_eq!(
            effects,
            [
                "!ReplicaSet/api-1: Is deleted too.",
                "!Pod/a: Is deleted too.",
                "!Pod/b: Is deleted too.",
                "!Service/web: Has no ready Pods left.",
                "!Ingress/shop: Leads to Service web, which has no ready Pods left.",
                "HorizontalPodAutoscaler/api: Has nothing left to scale.",
            ]
        );
        let (_, effects) = run(&all, "HorizontalPodAutoscaler", "api", Change::Delete);
        assert_eq!(
            effects,
            ["Deployment/api: Is no longer scaled automatically."]
        );
        let (_, effects) = run(&all, "Deployment", "api", scale(1));
        assert!(effect_on(&effects, "HorizontalPodAutoscaler/api").contains("can undo this"));
    }

    #[test]
    fn counts_the_pods_that_stay_when_scaling() {
        let (facts, effects) = run(&two_pods(), "Deployment", "api", scale(1));
        assert_eq!(facts, ["Stops 1 of 2 Pods.", "Frees 1 x nvidia.com/gpu."]);
        assert_eq!(
            effect_on(&effects, "Service/web"),
            "Keeps 1 of 2 ready Pods."
        );
        assert_eq!(effect_on(&effects, "Pod/a"), "none");

        // A ReplicaSet stops the Pod that is not ready first
        let all = shop(vec![not_ready(pod("a")), pod("b")]);
        let (_, effects) = run(&all, "Deployment", "api", scale(1));
        assert!(effects.is_empty(), "{effects:?}");

        let (facts, effects) = run(&two_pods(), "Deployment", "api", scale(5));
        assert!(
            facts.is_empty() && effects.is_empty(),
            "{facts:?} {effects:?}"
        );
    }

    #[test]
    fn a_stateful_set_stops_its_highest_numbers() {
        let set = object("StatefulSet", "db");
        let pods = [not_ready(pod("db-0")), pod("db-1"), pod("db-2")];
        let mut all: Vec<_> = pods
            .into_iter()
            .map(|p| owned(p, &set))
            .chain(front())
            .collect();
        all.push(set);
        let (_, effects) = run(&all, "StatefulSet", "db", scale(1));
        assert_eq!(
            effect_on(&effects, "Service/web"),
            "Has no ready Pods left."
        );
        assert_eq!(effect_on(&effects, "Pod/db-2"), "Stops.");
        let (_, effects) = run(&all, "StatefulSet", "db", scale(2));
        assert_eq!(
            effect_on(&effects, "Service/web"),
            "Keeps 1 of 2 ready Pods."
        );

        // Numbers from 1 on, so the last one stays
        find(&mut all, "StatefulSet").relations.first_ordinal = 1;
        let (facts, _) = run(&all, "StatefulSet", "db", scale(2));
        assert!(facts.is_empty(), "{facts:?}");
    }

    #[test]
    fn a_new_template_depends_on_the_update_strategy() {
        let service = |all: &[Object], change| {
            let (facts, effects) = run(all, "Deployment", "api", change);
            (facts.join(" "), effect_on(&effects, "Service/web"))
        };
        let mut all = two_pods();
        for (rollout, fact, effect) in [
            (
                Rollout::Rolling,
                "Replaces 2 Pods.",
                "Gets new Pods for 2 of its 2 ready ones.",
            ),
            (
                Rollout::Recreate,
                "Stops 2 Pods before it starts new ones.",
                "Has no ready Pods until new ones are ready.",
            ),
            (
                Rollout::Partial,
                "Can replace up to 2 Pods.",
                "Can get new Pods for up to 2 of its 2 ready ones.",
            ),
            (
                Rollout::OnDelete,
                "Its update strategy is OnDelete, so running Pods stay until someone deletes them.",
                "none",
            ),
            (
                Rollout::Paused,
                "Its rollout is paused, so running Pods stay until it is resumed.",
                "none",
            ),
        ] {
            find(&mut all, "Deployment").relations.rollout = rollout;
            assert_eq!(service(&all, RESTART), (fact.into(), effect.into()));
        }

        let one = shop(vec![pod("a")]);
        assert!(service(&one, RESTART).1.starts_with("Can be interrupted"));
        // New template and fewer Pods at once
        let both = |to| Change::Pods {
            scale_to: Some(to),
            template: Template::Changed,
        };
        assert_eq!(service(&two_pods(), both(0)).1, "Has no ready Pods left.");
        let (facts, effect) = service(&two_pods(), both(1));
        assert!(facts.starts_with("Stops 1 of 2 Pods.") && facts.ends_with("Replaces 1 Pod."));
        assert!(effect.starts_with("Can be interrupted"), "{effect}");
    }

    fn gpu_node(name: &str, gpus: i64, status: &str) -> Object {
        let mut node = object("Node", name);
        let gpus = GpuCounts::from([("nvidia.com/gpu".to_string(), gpus)]);
        node.gpu = Some(GpuFacts::Node {
            capacity: gpus.clone(),
            allocatable: gpus,
        });
        node.status_label = status.into();
        node
    }

    fn waiting(name: &str, gpus: i64) -> Object {
        let mut pod = pod(name);
        pod.node_name = None;
        if let Some(GpuFacts::Pod(facts)) = &mut pod.gpu {
            facts.requests = [("nvidia.com/gpu".to_string(), gpus)].into();
        }
        pod
    }

    fn warning(all: &[Object], kind: &str, name: &str, change: Change, nodes: &[Object]) -> String {
        let target = object(kind, name).resource_ref;
        let need = gpu_need(&target, change, all);
        let pods = all.iter().filter(|o| o.resource_ref.kind == "Pod");
        let pods: Vec<_> = pods.cloned().collect();
        need.and_then(|need| gpu_warning(&need, Some(nodes), Some(&pods)))
            .unwrap_or_default()
    }

    #[test]
    fn warns_if_a_new_pod_will_find_no_gpu() {
        let new_first = |pods| {
            let mut all = shop(pods);
            find(&mut all, "Deployment").relations.starts_new_first = true;
            all
        };
        let full = [gpu_node("n1", 1, "Ready")];
        let spare = [full[0].clone(), gpu_node("n2", 1, "Ready")];
        let closed = [
            gpu_node("n1", 1, "Ready,SchedulingDisabled"),
            gpu_node("n2", 1, "NotReady"),
        ];
        let restart =
            |all: &[Object], nodes: &[Object]| warning(all, "Deployment", "api", RESTART, nodes);

        // The old Pod holds the only GPU until the new one is ready
        let one = new_first(vec![pod("a")]);
        let found = restart(&one, &full);
        assert!(
            found.starts_with("The update will wait until a GPU is free"),
            "{found}"
        );
        assert!(found.contains("has 1 x nvidia.com/gpu free. The old Pods keep running. To avoid"));
        assert_eq!(restart(&one, &spare), "");
        assert!(restart(&one, &closed).contains("will wait"));
        let stuck = restart(&new_first(vec![waiting("a", 1)]), &[]);
        assert!(stuck.contains("will wait") && !stuck.contains("keep running"));

        // A DaemonSet has no strategy Recreate
        assert!(found.contains(", or the strategy to Recreate"));
        let mut set = object("DaemonSet", "agent");
        set.relations.starts_new_first = true;
        let agent = owned(pod("agent-a"), &set);
        let found = warning(&[set, agent], "DaemonSet", "agent", RESTART, &full);
        assert!(
            found.contains("maxUnavailable to 1. The old Pod"),
            "{found}"
        );

        // The old Pod stops first
        let old_first = shop(vec![pod("a")]);
        assert_eq!(restart(&old_first, &full), "");
        let found = restart(&old_first, &closed);
        assert!(found.contains("even after the old one stops"), "{found}");

        // Then another Pod can be faster, if the GPU is enough for it
        let with = |other: Object| {
            let mut all = shop(vec![pod("a")]);
            all.push(other);
            all
        };
        let rival = "no other GPU is free, and Pod rival in shop also waits";
        assert!(restart(&with(waiting("rival", 1)), &full).contains(rival));
        assert_eq!(restart(&with(waiting("rival", 1)), &spare), "");
        assert_eq!(restart(&with(waiting("rival", 2)), &full), "");
        let mut elsewhere = pod("rival");
        elsewhere.node_name = Some("n2".into());
        assert_eq!(restart(&with(elsewhere), &spare), "");
        let mut leaving = waiting("rival", 1);
        leaving.relations.terminating = true;
        assert_eq!(restart(&with(leaving), &full), "");
        let mut queued = waiting("rival", 1);
        if let Some(GpuFacts::Pod(facts)) = &mut queued.gpu {
            facts.held_back = true;
        }
        assert_eq!(restart(&with(queued), &full), "");

        // A Pod comes back after it was deleted, a Deployment does not
        let all = with(waiting("rival", 1));
        let delete = |kind, name| warning(&all, kind, name, Change::Delete, &full);
        assert!(delete("Pod", "a").contains(rival));
        assert_eq!(delete("Deployment", "api"), "");

        let paused = |rollout| {
            let mut all = new_first(vec![pod("a")]);
            find(&mut all, "Deployment").relations.rollout = rollout;
            restart(&all, &full)
        };
        assert_eq!(paused(Rollout::Paused) + &paused(Rollout::OnDelete), "");
    }

    #[test]
    fn counts_the_gpus_for_additional_pods() {
        let all = shop(vec![pod("a")]);
        let scaled = |to, free| {
            let nodes = [gpu_node("n1", 1, "Ready"), gpu_node("n2", free, "Ready")];
            warning(&all, "Deployment", "api", scale(to), &nodes)
        };
        assert!(scaled(2, 0).starts_with("The new Pod needs 1 x nvidia.com/gpu, and no node"));
        assert!(scaled(3, 0).starts_with("Each of the 2 new Pods needs 1 x nvidia.com/gpu"));
        assert!(scaled(4, 2).contains("only 2 of 3 find that free"));
        assert_eq!(scaled(3, 2) + &scaled(1, 0) + &scaled(0, 0), "");

        let target = object("Deployment", "api").resource_ref;
        let need = gpu_need(&target, scale(2), &all).unwrap();
        for (nodes, pods) in [(None, Some(&all[..])), (Some(&all[..]), None)] {
            assert!(
                gpu_warning(&need, nodes, pods)
                    .unwrap()
                    .contains("It is unknown")
            );
        }
        let mut no_gpu = pod("a");
        no_gpu.gpu = None;
        assert_eq!(gpu_need(&target, scale(2), &shop(vec![no_gpu])), None);
    }

    #[test]
    fn pods_that_stop_already_or_hold_no_gpu_do_not_count() {
        let mut leaving = pod("b");
        leaving.relations.terminating = true;
        let all = shop(vec![pod("a"), leaving]);
        let (facts, effects) = run(&all, "Pod", "a", Change::Delete);
        // Its ReplicaSet starts a new Pod, which takes the GPU again
        assert_eq!(
            facts,
            ["ReplicaSet api-1 can create it again.", "Stops 1 Pod."]
        );
        assert_eq!(
            effect_on(&effects, "Service/web"),
            "Can have no ready Pods until new ones start."
        );

        let mut waiting = not_ready(pod("a"));
        waiting.node_name = None;
        let (facts, _) = run(&shop(vec![waiting]), "Deployment", "api", scale(0));
        assert_eq!(facts, ["Stops 1 Pod."]);
    }

    #[test]
    fn says_if_an_owner_undoes_the_change() {
        let (facts, effects) = run(&two_pods(), "ReplicaSet", "api-1", scale(0));
        assert_eq!(
            facts,
            [
                "Deployment api manages this object and can undo the change.",
                "Stops 2 Pods."
            ]
        );
        assert!(effect_on(&effects, "Service/web").starts_with("Can have no ready Pods"));

        // An owner that is not its controller does not
        let mut all = two_pods();
        find(&mut all, "ReplicaSet").relations.controller = None;
        let (facts, _) = run(&all, "ReplicaSet", "api-1", scale(0));
        assert_eq!(facts, ["Stops 2 Pods.", "Frees 2 x nvidia.com/gpu."]);
    }

    #[test]
    fn deleting_a_job_deletes_its_pods() {
        let cron = object("CronJob", "nightly");
        let job = owned(object("Job", "train"), &cron);
        let mut ended = owned(pod("train-x"), &job);
        if let Some(GpuFacts::Pod(facts)) = &mut ended.gpu {
            facts.finished = true;
        }
        let mut all = vec![ended, job.clone(), cron];
        let owner = "CronJob nightly can still create new Jobs.";
        let (facts, effects) = run(&all, "Job", "train", Change::Delete);
        assert_eq!(facts, [owner]);
        assert_eq!(effects, ["!Pod/train-x: Is deleted too."]);

        all.push(owned(pod("train-y"), &job));
        let (facts, effects) = run(&all, "Job", "train", Change::Delete);
        assert_eq!(facts, [owner, "Stops 1 Pod.", "Frees 1 x nvidia.com/gpu."]);
        assert_eq!(effect_on(&effects, "Pod/train-y"), "Is deleted too.");
    }

    #[test]
    fn a_deleted_static_pod_keeps_running() {
        let node = object("Node", "n1");
        let all = [vec![owned(pod("etcd-n1"), &node)], front().into()].concat();
        let (facts, effects) = run(&all, "Pod", "etcd-n1", Change::Delete);
        assert_eq!(
            facts,
            ["The kubelet manages this Pod, so it keeps running."]
        );
        assert!(effects.is_empty(), "{effects:?}");
    }

    #[test]
    fn scaling_down_stops_pods_without_a_node_first() {
        let mut waiting = not_ready(pod("a"));
        waiting.node_name = None;
        let all = shop(vec![waiting, not_ready(pod("b"))]);
        let (facts, _) = run(&all, "Deployment", "api", scale(1));
        assert_eq!(facts, ["Stops 1 of 2 Pods."]);
    }

    #[test]
    fn a_job_that_waits_still_uses_its_secret() {
        let job = |name, status: &str| {
            let mut job = using(object("Job", name), "Secret", "token", UseKind::AtStart);
            job.status_label = status.into();
            job
        };
        let all = [
            job("queued", "Suspended"),
            job("done", "Complete"),
            job("bad", "Failed"),
        ];
        let (_, effects) = run(&all, "Secret", "token", Change::Delete);
        assert_eq!(
            effects,
            ["!Job/queued: Uses it. Running Pods stay, but new ones may not start."]
        );
    }

    #[test]
    fn an_edit_does_not_list_running_pods() {
        let (_, effects) = run(&two_pods(), "Deployment", "api", Change::Edit);
        assert_eq!(
            effects,
            ["ReplicaSet/api-1: Is created from this object, so it can change too."]
        );
    }

    #[test]
    fn a_deleted_node_stops_its_pods() {
        let mut all = two_pods();
        all.push(owned(pod("agent"), &object("DaemonSet", "agent")));
        all.push(owned(pod("etcd-n1"), &object("Node", "n1")));
        all.push(pod("bare"));
        let (facts, effects) = run(&all, "Node", "n1", Change::Delete);
        assert_eq!(
            facts,
            [
                "Stops 4 Pods.",
                "Interrupts Pods that use 4 x nvidia.com/gpu."
            ]
        );
        assert!(effect_on(&effects, "Pod/a").contains("on another node"));
        assert_eq!(effect_on(&effects, "Pod/agent"), "Stops.");
        assert!(effect_on(&effects, "Pod/bare").starts_with("Is lost"));
        assert_eq!(effect_on(&effects, "Pod/etcd-n1"), "none");
    }

    #[test]
    fn shows_who_uses_an_object_even_without_running_pods() {
        let settings = |o, how| using(o, "ConfigMap", "settings", how);
        let mut all = two_pods();
        let deployment = find(&mut all, "Deployment");
        *deployment = settings(deployment.clone(), UseKind::AtStart);
        all.push(settings(object("CronJob", "nightly"), UseKind::Mounted));
        let both = settings(object("StatefulSet", "db"), UseKind::AtStart);
        all.push(settings(both, UseKind::Mounted));
        all.push(using(
            object("Ingress", "tls"),
            "Secret",
            "settings",
            UseKind::Other,
        ));
        let (facts, effects) = run(&all, "ConfigMap", "settings", Change::Edit);
        assert!(facts.is_empty(), "{facts:?}");
        assert!(effect_on(&effects, "Deployment/api").starts_with("Reads it at the start"));
        assert!(effect_on(&effects, "CronJob/nightly").starts_with("Mounts it"));
        assert!(effect_on(&effects, "StatefulSet/db").starts_with("Reads values at the start"));
        let (_, effects) = run(&all, "Secret", "settings", Change::Delete);
        assert_eq!(
            effects,
            ["!Ingress/tls: Uses it for TLS, so it can lose its certificate."]
        );

        let all = [using(
            pod("a"),
            "PersistentVolumeClaim",
            "data",
            UseKind::Mounted,
        )];
        let (facts, effects) = run(&all, "PersistentVolumeClaim", "data", Change::Delete);
        assert!(facts[0].contains("reclaim policy"));
        assert!(effects[0].contains("The claim stays until no Pod uses it"));
    }

    #[test]
    fn follows_routes_and_namespaces() {
        let all = two_pods();
        let (_, effects) = run(&all, "Service", "web", Change::Delete);
        assert_eq!(
            effects,
            ["!Ingress/shop: Leads to Service web, which is deleted."]
        );
        let (_, effects) = run(&all, "Ingress", "shop", Change::Delete);
        assert_eq!(
            effects,
            ["!Service/web: Is no longer reached through this Ingress."]
        );
        let (facts, effects) = run(&all, "Namespace", "shop", Change::Delete);
        assert!(facts[0].starts_with("Deletes everything"));
        assert_eq!(effects.len(), all.len());
    }

    #[test]
    fn says_what_it_does_not_know() {
        for kind in ["Pod", "Service", "Widget", "Node", "Deployment"] {
            let (facts, _) = run(&two_pods(), kind, "x", Change::Edit);
            assert!(
                facts[0].contains("does not know what this edit does"),
                "{facts:?}"
            );
        }
        let cron = object("CronJob", "nightly");
        let all = [owned(object("Job", "nightly-1"), &cron), cron];
        let (facts, effects) = run(&all, "CronJob", "nightly", Change::Edit);
        assert_eq!(facts, ["Only new Jobs use the change."]);
        assert!(effects.is_empty(), "{effects:?}");

        // Two objects that own each other, and one with a second owner
        let (a, b) = (object("Widget", "a"), object("Widget", "b"));
        let shared = owned(
            owned(object("ConfigMap", "c"), &a),
            &object("Widget", "other"),
        );
        let all = [owned(a.clone(), &b), owned(b, &a), shared];
        let (facts, effects) = run(&all, "Widget", "a", Change::Delete);
        assert!(
            facts
                .iter()
                .any(|f| f.contains("does not know what else uses this Widget"))
        );
        assert_eq!(effects, ["!Widget/b: Is deleted too."]);
    }
}
