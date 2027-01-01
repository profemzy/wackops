//! Works out what else a change affects, only from fields of the objects.

use crate::api_group;
use std::collections::{BTreeMap, HashSet};
use wackops_domain::{
    AffectedObject, BlastRadius, GpuCounts, GpuFacts, HealthStatus, ResourceRef, ResourceSummary,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    Delete,
    ScaleTo(i32),
    /// All Pods are replaced by new ones.
    ReplacePods,
    /// The object stays, with other content.
    Edit,
}

/// Kinds of which the code below knows who uses them.
const KNOWN_KINDS: [&str; 18] = [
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
];

pub fn blast_radius(target: &ResourceRef, change: Change, all: &[ResourceSummary]) -> BlastRadius {
    let root = all.iter().find(|r| same_object(&r.resource_ref, target));
    let uid = root.map_or(target.uid.as_str(), |r| r.resource_ref.uid.as_str());
    let mut result = BlastRadius::default();
    let owned = owned_by(uid, all);

    if !KNOWN_KINDS.contains(&target.kind.as_str()) && target.kind != "ServiceAccount" {
        let kind = &target.kind;
        result.facts.push(format!(
            "WackOps does not know what else uses this {kind}, only what was created from it."
        ));
    }
    if change == Change::Delete {
        match target.kind.as_str() {
            "Namespace" => result.facts.push(
                "Deletes everything in this namespace, also objects that are not listed here."
                    .into(),
            ),
            "CustomResourceDefinition" => result
                .facts
                .push("Deletes all objects of this kind in every namespace.".into()),
            _ => {}
        }
        if let Some(owner) = root
            .and_then(|r| r.owner_refs.first())
            .filter(|o| o.kind != "Node")
        {
            result.facts.push(format!(
                "{} {} can create it again.",
                owner.kind, owner.name
            ));
        }
        for object in owned.iter().filter(|o| !is_old_revision(o)) {
            result.add(object, "Is deleted too.", true);
        }
        if target.kind == "Namespace" {
            let inside = |r: &&ResourceSummary| {
                r.resource_ref.namespace.as_deref() == Some(target.name.as_str())
            };
            for object in all.iter().filter(inside) {
                result.add(object, "Is deleted too.", true);
            }
        }
    }
    add_users(&mut result, target, change, all);

    let pods = stopped_or_replaced(target, change, &owned, all);
    add_pod_facts(&mut result, target, change, &pods);
    add_services(&mut result, target, change, &pods, all);
    add_autoscalers(&mut result, target, change, all);
    if change == Change::Edit {
        for object in owned
            .iter()
            .filter(|o| o.resource_ref.kind != "Pod" && !is_old_revision(o))
        {
            result.add(
                object,
                "Is created from this object, so it can change too.",
                false,
            );
        }
    }
    result
}

trait Add {
    fn add(&mut self, object: &ResourceSummary, effect: &str, is_loss: bool);
}

impl Add for BlastRadius {
    /// Keeps the first effect of an object.
    fn add(&mut self, object: &ResourceSummary, effect: &str, is_loss: bool) {
        let known = |a: &AffectedObject| a.resource.uid == object.resource_ref.uid;
        if !self.affected.iter().any(known) {
            self.affected.push(AffectedObject {
                resource: object.resource_ref.clone(),
                effect: effect.into(),
                is_loss,
            });
        }
    }
}

fn same_object(a: &ResourceRef, b: &ResourceRef) -> bool {
    a.kind == b.kind
        && api_group(&a.api_version) == api_group(&b.api_version)
        && a.namespace == b.namespace
        && a.name == b.name
}

/// Everything that exists because of the object `uid`, directly or through other objects.
fn owned_by<'a>(uid: &str, all: &'a [ResourceSummary]) -> Vec<&'a ResourceSummary> {
    let mut children: BTreeMap<&str, Vec<&ResourceSummary>> = BTreeMap::new();
    for object in all {
        for owner in &object.owner_refs {
            children.entry(owner.uid.as_str()).or_default().push(object);
        }
    }
    let mut seen = HashSet::from([uid]);
    let mut queue = vec![uid];
    let mut found = Vec::new();
    while let Some(next) = queue.pop() {
        for child in children.get(next).into_iter().flatten() {
            let uid = child.resource_ref.uid.as_str();
            if seen.insert(uid) {
                queue.push(uid);
                found.push(*child);
            }
        }
    }
    found
}

/// The running Pods that the change can stop or replace.
fn stopped_or_replaced<'a>(
    target: &ResourceRef,
    change: Change,
    owned: &[&'a ResourceSummary],
    all: &'a [ResourceSummary],
) -> Vec<&'a ResourceSummary> {
    let running = |r: &&ResourceSummary| is_running(r);
    let all_running = || all.iter().filter(running);
    match (change, target.kind.as_str()) {
        (Change::Edit, _) => Vec::new(),
        (Change::Delete, "Pod") => all_running()
            .filter(|p| same_object(&p.resource_ref, target))
            .collect(),
        (Change::Delete, "Node") => all_running()
            .filter(|p| p.node_name.as_deref() == Some(target.name.as_str()))
            .collect(),
        (Change::Delete, "Namespace") => all_running()
            .filter(|p| p.resource_ref.namespace.as_deref() == Some(target.name.as_str()))
            .collect(),
        _ => owned.iter().copied().filter(running).collect(),
    }
}

fn add_pod_facts(
    result: &mut BlastRadius,
    target: &ResourceRef,
    change: Change,
    pods: &[&ResourceSummary],
) {
    let count = pods.len();
    let stopped = match change {
        Change::Delete => count,
        Change::ScaleTo(wanted) => count.saturating_sub(wanted.max(0) as usize),
        Change::ReplacePods => {
            if count > 0 {
                let unless = match target.kind.as_str() {
                    "StatefulSet" | "DaemonSet" => ", unless its update strategy is OnDelete",
                    _ => "",
                };
                let pods = plural(count, "running Pod");
                result.facts.push(format!("Replaces {pods}{unless}."));
            }
            return;
        }
        Change::Edit => return,
    };
    if stopped == 0 {
        return;
    }
    result.facts.push(if stopped < count {
        format!("Stops {stopped} of {count} running Pods.")
    } else {
        format!("Stops {}.", plural(count, "running Pod"))
    });
    // Which Pods stop is only known if all of them do
    if stopped == count {
        let mut gpus = GpuCounts::new();
        for pod in pods {
            let Some(GpuFacts::Pod(facts)) = &pod.gpu else {
                continue;
            };
            for (resource, count) in &facts.requests {
                *gpus.entry(resource.clone()).or_default() += count;
            }
        }
        let gpus: Vec<_> = gpus.iter().map(|(r, n)| format!("{n} x {r}")).collect();
        if !gpus.is_empty() {
            result.facts.push(format!("Frees {}.", gpus.join(", ")));
        }
        for pod in pods
            .iter()
            .filter(|p| !same_object(&p.resource_ref, target))
        {
            let owner = pod.owner_refs.first().map(|owner| owner.kind.as_str());
            let effect = match (target.kind.as_str(), owner) {
                ("Node", None) => "Is lost, because no controller starts it again.",
                ("Node", Some(kind)) if kind != "DaemonSet" => {
                    "Stops. Its controller can start it on another node."
                }
                _ => "Stops.",
            };
            result.add(pod, effect, true);
        }
    }
}

/// Services that the Pods answer for, and the routes that lead to them.
fn add_services(
    result: &mut BlastRadius,
    target: &ResourceRef,
    change: Change,
    pods: &[&ResourceSummary],
    all: &[ResourceSummary],
) {
    let hit: HashSet<&str> = pods.iter().map(|p| p.resource_ref.uid.as_str()).collect();
    for service in all.iter().filter(|r| r.resource_ref.kind == "Service") {
        let of_target = same_object(&service.resource_ref, target);
        let uid = &service.resource_ref.uid;
        let deleted_too = change == Change::Delete
            && result
                .affected
                .iter()
                .any(|a| a.resource.uid == *uid && a.is_loss);
        let (effect, is_loss) = if deleted_too {
            ("is deleted".to_string(), true)
        } else if of_target {
            match change {
                Change::Delete => ("is deleted".to_string(), true),
                _ => ("changes".to_string(), false),
            }
        } else {
            let ready: Vec<_> = selected_pods(service, all)
                .filter(|p| is_ready(p))
                .collect();
            let ready_hit = ready
                .iter()
                .filter(|p| hit.contains(p.resource_ref.uid.as_str()))
                .count();
            if ready_hit == 0 {
                continue;
            }
            let lost = match change {
                // Kubernetes first stops the Pods that are not ready
                Change::ScaleTo(wanted) => ready_hit.saturating_sub(wanted.max(0) as usize),
                _ => ready_hit,
            };
            let (left, count) = (ready.len() - lost, ready.len());
            match change {
                _ if lost == 0 => continue,
                Change::ReplacePods if count == 1 => (
                    "can be interrupted, because its only ready Pod is replaced".into(),
                    true,
                ),
                Change::ReplacePods => (
                    format!("gets new Pods for {lost} of its {count} ready ones"),
                    false,
                ),
                _ if left == 0 => ("has no ready Pods left".into(), true),
                _ => (format!("keeps {left} of {count} ready Pods"), false),
            }
        };
        if !of_target {
            result.add(service, &sentence(&effect), is_loss);
        }
        let name = &service.resource_ref.name;
        for route in all.iter().filter(|r| leads_to(r, service)) {
            let effect = format!("Leads to Service {name}, which {effect}.");
            result.add(route, &effect, is_loss);
        }
    }
}

fn selected_pods<'a>(
    service: &'a ResourceSummary,
    all: &'a [ResourceSummary],
) -> impl Iterator<Item = &'a ResourceSummary> {
    all.iter().filter(|pod| {
        pod.resource_ref.namespace == service.resource_ref.namespace
            && !service.selector.is_empty()
            && service
                .selector
                .iter()
                .all(|(k, v)| pod.labels.get(k) == Some(v))
            && is_running(pod)
    })
}

fn leads_to(route: &ResourceSummary, service: &ResourceSummary) -> bool {
    let service = &service.resource_ref;
    let same_namespace = route.resource_ref.namespace == service.namespace;
    let full_name = format!(
        "{}/{}",
        service.namespace.as_deref().unwrap_or_default(),
        service.name
    );
    let mut backends = route.ingress_backends.iter();
    backends.any(|b| *b == full_name || (same_namespace && *b == service.name))
}

/// Pods that use a ConfigMap, Secret, volume claim or ServiceAccount, shown as their workload.
fn add_users(
    result: &mut BlastRadius,
    target: &ResourceRef,
    change: Change,
    all: &[ResourceSummary],
) {
    for pod in all.iter().filter(|r| is_running(r)) {
        let mut uses = pod.config_refs.iter().filter(|c| {
            api_group(&target.api_version).is_empty()
                && c.kind == target.kind
                && c.name == target.name
                && pod.resource_ref.namespace == target.namespace
        });
        let Some(first) = uses.next() else { continue };
        let at_start = |field: &str| field.contains(".env.") || field.contains(".envFrom.");
        let reads_at_start =
            at_start(&first.provenance_field) || uses.any(|c| at_start(&c.provenance_field));
        let (effect, is_loss) = match (change, target.kind.as_str()) {
            (Change::Delete, "PersistentVolumeClaim") => (
                "Uses it. The claim is only deleted after its Pods are gone.",
                true,
            ),
            (Change::Delete, _) => (
                "Uses it. Running Pods stay, but new ones may not start.",
                true,
            ),
            (_, "ConfigMap" | "Secret") if reads_at_start => (
                "Reads it at the start, so running Pods keep the old values until a restart.",
                false,
            ),
            (_, "ConfigMap" | "Secret") => (
                "Mounts it. The files change without a restart, except for subPath mounts.",
                false,
            ),
            _ => ("Uses it.", false),
        };
        result.add(workload_of(pod, all), effect, is_loss);
    }
}

/// The outermost owner of a Pod that was read, or the Pod itself.
fn workload_of<'a>(pod: &'a ResourceSummary, all: &'a [ResourceSummary]) -> &'a ResourceSummary {
    let mut top = pod;
    // Owners are never nested this deep, unless they form a circle
    for _ in 0..8 {
        let owner = top.owner_refs.iter().find_map(|owner| {
            all.iter()
                .find(|r| r.resource_ref.uid == owner.uid && r.resource_ref.kind != "Node")
        });
        match owner {
            Some(owner) => top = owner,
            None => break,
        }
    }
    top
}

fn add_autoscalers(
    result: &mut BlastRadius,
    target: &ResourceRef,
    change: Change,
    all: &[ResourceSummary],
) {
    let effect = match change {
        Change::ScaleTo(0) => "Stops scaling this object while it is set to 0.",
        Change::ScaleTo(_) => "Sets the number of Pods itself, so it can undo this change.",
        Change::Delete => "Has nothing left to scale.",
        Change::ReplacePods | Change::Edit => return,
    };
    for scaler in all
        .iter()
        .filter(|r| r.resource_ref.kind == "HorizontalPodAutoscaler")
    {
        let scales = scaler.scale_target.as_ref().is_some_and(|(kind, name)| {
            *kind == target.kind
                && *name == target.name
                && scaler.resource_ref.namespace == target.namespace
        });
        if scales {
            result.add(scaler, effect, false);
        }
    }
}

/// A Deployment keeps an empty ReplicaSet for each of its older versions.
fn is_old_revision(object: &ResourceSummary) -> bool {
    object.resource_ref.kind == "ReplicaSet" && object.replicas_desired == Some(0)
}

/// The Pod exists and has not ended.
fn is_running(object: &ResourceSummary) -> bool {
    object.resource_ref.kind == "Pod"
        && match &object.gpu {
            Some(GpuFacts::Pod(facts)) => !facts.finished,
            _ => !matches!(object.status_label.as_str(), "Succeeded" | "Failed"),
        }
}

fn is_ready(pod: &ResourceSummary) -> bool {
    match &pod.gpu {
        Some(GpuFacts::Pod(facts)) => facts.ready,
        _ => pod.health == HealthStatus::Healthy,
    }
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
    use crate::tests::make_resource;
    use wackops_domain::{ConfigRefTarget, OwnerRefSummary, PodGpuFacts};

    fn object(kind: &str, name: &str) -> ResourceSummary {
        make_resource(kind, Some("shop"), name, &format!("{kind}-{name}"))
    }

    fn owned(mut object: ResourceSummary, by: &ResourceSummary) -> ResourceSummary {
        object.owner_refs.push(OwnerRefSummary {
            kind: by.resource_ref.kind.clone(),
            name: by.resource_ref.name.clone(),
            uid: by.resource_ref.uid.clone(),
            api_version: by.resource_ref.api_version.clone(),
        });
        object
    }

    /// Deployment `api` with two Pods, one GPU each, behind a Service and an Ingress.
    fn shop() -> Vec<ResourceSummary> {
        let deployment = object("Deployment", "api");
        let set = owned(object("ReplicaSet", "api-1"), &deployment);
        let pod = |name: &str| {
            let mut pod = owned(object("Pod", name), &set);
            pod.labels = [("app".to_string(), "api".to_string())].into();
            pod.node_name = Some("n1".into());
            pod.config_refs = vec![ConfigRefTarget {
                kind: "ConfigMap".into(),
                name: "settings".into(),
                provenance_field: "spec.containers[api].envFrom.configMapRef".into(),
            }];
            pod.gpu = Some(GpuFacts::Pod(PodGpuFacts {
                requests: [("nvidia.com/gpu".to_string(), 1)].into(),
                ready: true,
                ..Default::default()
            }));
            pod
        };
        let mut service = object("Service", "web");
        service.selector = [("app".to_string(), "api".to_string())].into();
        let mut ingress = object("Ingress", "shop");
        ingress.ingress_backends = vec!["web".into()];
        let mut scaler = object("HorizontalPodAutoscaler", "api");
        scaler.scale_target = Some(("Deployment".into(), "api".into()));
        let (a, b) = (pod("a"), pod("b"));
        vec![
            deployment,
            set,
            a,
            b,
            service,
            ingress,
            scaler,
            object("ConfigMap", "settings"),
        ]
    }

    fn run(all: &[ResourceSummary], kind: &str, name: &str, change: Change) -> BlastRadius {
        let mut target = object(kind, name).resource_ref;
        if matches!(kind, "Node" | "Namespace") {
            target.namespace = None;
        }
        blast_radius(&target, change, all)
    }

    /// `kind/name: effect` of each affected object, with `!` for a loss.
    fn effects(result: &BlastRadius) -> Vec<String> {
        let line = |a: &AffectedObject| {
            let mark = if a.is_loss { "!" } else { "" };
            format!(
                "{mark}{}/{}: {}",
                a.resource.kind, a.resource.name, a.effect
            )
        };
        result.affected.iter().map(line).collect()
    }

    #[test]
    fn follows_a_deleted_workload_to_its_routes() {
        let mut all = shop();
        let mut old = owned(object("ReplicaSet", "api-0"), &all[0]);
        old.replicas_desired = Some(0);
        all.push(old);
        let result = run(&all, "Deployment", "api", Change::Delete);
        assert_eq!(
            result.facts,
            ["Stops 2 running Pods.", "Frees 2 x nvidia.com/gpu."]
        );
        let effects = effects(&result);
        for expected in [
            "!ReplicaSet/api-1: Is deleted too.",
            "!Pod/a: Is deleted too.",
            "!Service/web: Has no ready Pods left.",
            "!Ingress/shop: Leads to Service web, which has no ready Pods left.",
            "HorizontalPodAutoscaler/api: Has nothing left to scale.",
        ] {
            assert!(
                effects.iter().any(|e| e == expected),
                "{expected}: {effects:#?}"
            );
        }
        assert!(!effects.iter().any(|e| e.contains("api-0")), "{effects:#?}");
    }

    #[test]
    fn counts_the_pods_that_stay_when_scaling() {
        let mut all = shop();
        let result = run(&all, "Deployment", "api", Change::ScaleTo(1));
        assert_eq!(result.facts, ["Stops 1 of 2 running Pods."]);
        assert_eq!(
            effects(&result),
            [
                "Service/web: Keeps 1 of 2 ready Pods.",
                "Ingress/shop: Leads to Service web, which keeps 1 of 2 ready Pods.",
                "HorizontalPodAutoscaler/api: Sets the number of Pods itself, so it can undo this change.",
            ]
        );

        // Kubernetes stops the Pod that is not ready first
        if let Some(GpuFacts::Pod(facts)) = &mut all[2].gpu {
            facts.ready = false;
        }
        let result = run(&all, "Deployment", "api", Change::ScaleTo(1));
        assert_eq!(effects(&result).len(), 1, "{result:?}");

        let up = run(&all, "Deployment", "api", Change::ScaleTo(5));
        assert!(up.facts.is_empty(), "{up:?}");
    }

    #[test]
    fn a_restart_can_interrupt_a_service_with_one_pod() {
        let mut all = shop();
        let result = run(&all, "Deployment", "api", Change::ReplacePods);
        assert_eq!(result.facts, ["Replaces 2 running Pods."]);
        assert!(result.affected.iter().all(|a| !a.is_loss), "{result:?}");

        all.remove(3);
        let result = run(&all, "Deployment", "api", Change::ReplacePods);
        assert_eq!(
            effects(&result)[0],
            "!Service/web: Can be interrupted, because its only ready Pod is replaced."
        );
    }

    #[test]
    fn shows_the_workloads_that_use_a_config_map() {
        let all = shop();
        assert_eq!(
            effects(&run(&all, "ConfigMap", "settings", Change::Edit)),
            [
                "Deployment/api: Reads it at the start, so running Pods keep the old values until a restart."
            ]
        );
        assert_eq!(
            effects(&run(&all, "ConfigMap", "settings", Change::Delete)),
            ["!Deployment/api: Uses it. Running Pods stay, but new ones may not start."]
        );
        assert!(
            run(&all, "Secret", "settings", Change::Edit)
                .affected
                .is_empty()
        );
    }

    #[test]
    fn follows_nodes_services_and_namespaces() {
        let all = shop();
        let mut agent = owned(object("Pod", "agent"), &object("DaemonSet", "agent"));
        agent.node_name = Some("n1".into());
        let with_agent = [all.clone(), vec![agent]].concat();
        let node = run(&with_agent, "Node", "n1", Change::Delete);
        assert!(
            effects(&node).contains(&"!Pod/agent: Stops.".into()),
            "{node:?}"
        );
        assert!(
            effects(&node)
                .contains(&"!Pod/a: Stops. Its controller can start it on another node.".into()),
            "{node:?}"
        );
        assert_eq!(
            effects(&run(&all, "Service", "web", Change::Delete)),
            ["!Ingress/shop: Leads to Service web, which is deleted."]
        );
        let namespace = run(&all, "Namespace", "shop", Change::Delete);
        assert_eq!(namespace.affected.len(), all.len());
        assert!(namespace.facts[0].starts_with("Deletes everything"));
        let pod = run(&all, "Pod", "a", Change::Delete);
        assert_eq!(pod.facts[0], "ReplicaSet api-1 can create it again.");
        assert!(effects(&pod).contains(&"Service/web: Keeps 1 of 2 ready Pods.".into()));
    }

    #[test]
    fn says_what_it_does_not_know_and_survives_a_circle_of_owners() {
        let (a, b) = (object("Widget", "a"), object("Widget", "b"));
        let all = [owned(a.clone(), &b), owned(b, &a)];
        let result = run(&all, "Widget", "a", Change::Delete);
        assert_eq!(effects(&result), ["!Widget/b: Is deleted too."]);
        assert!(result.facts[0].contains("does not know what else uses this Widget"));
    }
}
