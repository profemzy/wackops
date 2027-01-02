//! Keeps the Pods of the demo cluster in step with changes, as controllers do in a real one.

use crate::demo::DemoCluster;
use chrono::Utc;
use std::collections::HashSet;
use wackops_domain::{GpuFacts, HealthStatus, ResourceRef, ResourceSummary};

/// What a new Pod of a workload looks like.
#[derive(Debug, Clone)]
pub struct PodTemplate {
    pub placed: ResourceSummary,
    /// The Pod if no node has enough free GPUs.
    pub waiting: Option<ResourceSummary>,
}

fn is_ready(pod: &ResourceSummary) -> bool {
    pod.status_label == "Running" && pod.health == HealthStatus::Healthy
}

fn is_same(a: &ResourceRef, b: &ResourceRef) -> bool {
    a.kind == b.kind && a.name == b.name && a.namespace == b.namespace
}

impl DemoCluster {
    pub fn scale(&mut self, target: &ResourceRef, wanted: i32) {
        if let Some(uid) = self.uid_of(target) {
            self.run_pods(&uid, wanted);
        }
    }

    /// Deletes an object with everything that it controls. Its own controller replaces it.
    pub fn delete(&mut self, target: &ResourceRef) {
        let Some(uid) = self.uid_of(target) else {
            return;
        };
        let mut gone = self.family(&uid);
        let root = self.root_of(&uid);
        if root != uid && target.kind != "Pod" {
            gone.remove(&uid);
        }
        self.resources
            .retain(|r| !gone.contains(&r.resource_ref.uid));
        let root = self.resources.iter().find(|r| r.resource_ref.uid == root);
        if let Some((uid, wanted)) =
            root.and_then(|r| Some((r.resource_ref.uid.clone(), r.replicas_desired?)))
        {
            self.run_pods(&uid, wanted);
        }
    }

    fn uid_of(&self, target: &ResourceRef) -> Option<String> {
        let mut all = self.resources.iter().map(|r| &r.resource_ref);
        all.find(|r| is_same(r, target)).map(|r| r.uid.clone())
    }

    /// An object and all that exists because of it.
    fn family(&self, uid: &str) -> HashSet<String> {
        let mut family = HashSet::from([uid.to_string()]);
        loop {
            let before = family.len();
            for object in &self.resources {
                let controller = object.relations.controller.as_ref();
                if controller.is_some_and(|c| family.contains(c)) {
                    family.insert(object.resource_ref.uid.clone());
                }
            }
            if family.len() == before {
                return family;
            }
        }
    }

    /// The workload that an object belongs to in the end, or the object itself.
    fn root_of(&self, uid: &str) -> String {
        let find = |uid: &str| self.resources.iter().find(|r| r.resource_ref.uid == uid);
        let mut root = uid;
        while let Some(controller) = find(root).and_then(|r| r.relations.controller.as_deref()) {
            if find(controller).is_none() {
                break;
            }
            root = controller;
        }
        root.to_string()
    }

    fn run_pods(&mut self, workload: &str, wanted: i32) {
        // A ReplicaSet of a Deployment has the same Pods
        let root = self.root_of(workload);
        let family = self.family(&root);
        let is_pod = |r: &ResourceSummary| {
            r.resource_ref.kind == "Pod" && family.contains(&r.resource_ref.uid)
        };
        // A ReplicaSet stops the Pods that are not ready first, then the newest ones
        let mut pods: Vec<_> = self.resources.iter().filter(|r| is_pod(r)).collect();
        pods.sort_by_key(|pod| !is_ready(pod));
        let extra = pods.iter().skip(wanted as usize);
        let extra: HashSet<_> = extra.map(|pod| pod.resource_ref.uid.clone()).collect();
        let missing = (wanted as usize).saturating_sub(pods.len());
        self.resources
            .retain(|r| !extra.contains(&r.resource_ref.uid));
        for _ in 0..missing {
            if let Some(pod) = self.new_pod(&root) {
                self.resources.push(pod);
            }
        }

        let family = self.family(&root);
        let (mut pods, mut workloads) = (Vec::new(), Vec::new());
        for object in &mut self.resources {
            if family.contains(&object.resource_ref.uid) {
                match object.resource_ref.kind.as_str() {
                    "Pod" => pods.push(is_ready(object)),
                    _ => workloads.push(object),
                }
            }
        }
        let ready = pods.iter().filter(|ready| **ready).count() as i32;
        for workload in workloads {
            workload.replicas_desired = Some(wanted);
            workload.replicas_ready = Some(ready);
            for count in [
                &mut workload.replicas_available,
                &mut workload.replicas_updated,
            ] {
                *count = count.map(|_| ready);
            }
            workload.replicas_updated = workload.replicas_updated.map(|_| pods.len() as i32);
            if let Some(shown) = workload.summary_fields.get_mut("Replicas") {
                *shown = format!("{ready}/{wanted}");
            }
            let (label, health) = match ready {
                _ if wanted == 0 => ("Scaled to 0", HealthStatus::Info),
                0 => ("Unavailable", HealthStatus::Danger),
                _ if ready < wanted => ("Progressing", HealthStatus::Warning),
                _ => ("Healthy", HealthStatus::Healthy),
            };
            (workload.status_label, workload.health) = (label.into(), health);
        }
    }

    fn new_pod(&mut self, workload: &str) -> Option<ResourceSummary> {
        let template = self.pod_templates.get(workload)?;
        let mut pod = match &template.waiting {
            Some(waiting) if !self.has_gpus_for(&template.placed) => waiting.clone(),
            _ => template.placed.clone(),
        };
        self.pods_started += 1;
        let number = self.pods_started;
        let (base, end) = pod.resource_ref.name.rsplit_once('-')?;
        let end = match end.parse::<u32>() {
            Ok(_) => {
                let names: HashSet<_> = self
                    .resources
                    .iter()
                    .map(|r| &r.resource_ref.name)
                    .collect();
                let mut free = (0..).map(|n| n.to_string());
                free.find(|n| !names.contains(&format!("{base}-{n}")))?
            }
            Err(_) => {
                let letter = |n: u32| b"bcdfghjklmnpqrstvwxz2456789"[(n % 27) as usize] as char;
                [number * 7, number * 11 + 3, number / 27, number * 5 + 8]
                    .map(letter)
                    .iter()
                    .collect()
            }
        };
        pod.resource_ref.name = format!("{base}-{end}");
        pod.resource_ref.uid = format!("demo-pod-new-{number}");
        (pod.created_at, pod.age_seconds) = (Some(Utc::now()), Some(0));
        if let Some((net, _)) = pod.pod_ip.as_deref().and_then(|ip| ip.rsplit_once('.')) {
            pod.pod_ip = Some(format!("{net}.{}", 100 + number % 150));
        }
        if pod.restarts.is_some_and(|count| count > 1) {
            pod.restarts = Some(1);
            pod.summary_fields.insert("Restarts".into(), "1".into());
            for container in &mut pod.containers {
                container.restarts = container.restarts.min(1);
            }
        }
        Some(pod)
    }

    fn has_gpus_for(&self, pod: &ResourceSummary) -> bool {
        let Some(GpuFacts::Pod(wanted)) = &pod.gpu else {
            return true;
        };
        let node = self.resources.iter().find(|r| {
            r.resource_ref.kind == "Node" && Some(&r.resource_ref.name) == pod.node_name.as_ref()
        });
        let Some(GpuFacts::Node { allocatable, .. }) = node.and_then(|n| n.gpu.as_ref()) else {
            return false;
        };
        wanted.requests.iter().all(|(resource, count)| {
            let on_node = self
                .resources
                .iter()
                .filter(|r| r.node_name == pod.node_name);
            let used: i64 = on_node
                .filter_map(|r| match &r.gpu {
                    Some(GpuFacts::Pod(facts)) => facts.requests.get(resource),
                    _ => None,
                })
                .sum();
            allocatable.get(resource).copied().unwrap_or(0) - used >= *count
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn named<'a>(demo: &'a DemoCluster, kind: &str, name: &str) -> &'a ResourceSummary {
        let mut all = demo.resources.iter();
        all.find(|r| r.resource_ref.kind == kind && r.resource_ref.name == name)
            .unwrap()
    }

    fn pods<'a>(demo: &'a DemoCluster, start: &str) -> Vec<&'a ResourceSummary> {
        let all = demo.resources.iter();
        all.filter(|r| r.resource_ref.kind == "Pod" && r.resource_ref.name.starts_with(start))
            .collect()
    }

    fn scaled(name: &str, kind: &str, to: &[i32]) -> DemoCluster {
        let mut demo = DemoCluster::primary();
        let target = named(&demo, kind, name).resource_ref.clone();
        for wanted in to {
            demo.scale(&target, *wanted);
            let workload = named(&demo, kind, name);
            assert_eq!(workload.replicas_desired, Some(*wanted));
            assert_eq!(pods(&demo, name).len() as i32, *wanted, "{name}");
            let ready = pods(&demo, name).iter().filter(|p| is_ready(p)).count() as i32;
            assert_eq!(workload.replicas_ready, Some(ready), "{name}");
            assert_eq!(
                workload.summary_fields["Replicas"],
                format!("{ready}/{wanted}")
            );
            let uids: HashSet<_> = demo.resources.iter().map(|r| &r.resource_ref.uid).collect();
            let names: HashSet<_> = pods(&demo, "")
                .iter()
                .map(|r| &r.resource_ref.name)
                .collect();
            assert_eq!(uids.len(), demo.resources.len());
            assert_eq!(names.len(), pods(&demo, "").len());
        }
        demo
    }

    fn state(demo: &DemoCluster, kind: &str, name: &str) -> (String, HealthStatus) {
        let found = named(demo, kind, name);
        (found.status_label.clone(), found.health)
    }

    #[test]
    fn scaling_changes_the_pods_and_the_replica_set() {
        let demo = scaled("checkout-api", "Deployment", &[0]);
        let none = ("Scaled to 0".into(), HealthStatus::Info);
        assert_eq!(state(&demo, "Deployment", "checkout-api"), none);
        assert_eq!(state(&demo, "ReplicaSet", "checkout-api-6f9c8d"), none);

        let demo = scaled("checkout-api", "Deployment", &[0, 3, 1, 40]);
        let healthy = ("Healthy".into(), HealthStatus::Healthy);
        assert_eq!(state(&demo, "Deployment", "checkout-api"), healthy);
        let set = named(&demo, "ReplicaSet", "checkout-api-6f9c8d");
        assert_eq!(
            (set.replicas_desired, set.replicas_ready),
            (Some(40), Some(40))
        );
        for pod in pods(&demo, "checkout-api") {
            assert_eq!(
                pod.relations.controller.as_deref(),
                Some("demo-rs-checkout")
            );
        }
        // The oldest Pod stays
        let kept = scaled("checkout-api", "Deployment", &[1]);
        assert_eq!(pods(&kept, "checkout")[0].resource_ref.uid, "demo-pod-1");
    }

    #[test]
    fn new_pods_of_a_broken_workload_are_broken_too() {
        let demo = scaled("ledger-worker", "Deployment", &[2]);
        let unavailable = ("Unavailable".into(), HealthStatus::Danger);
        assert_eq!(state(&demo, "Deployment", "ledger-worker"), unavailable);
        assert_eq!(pods(&demo, "ledger-worker")[1].restarts, Some(1));
    }

    #[test]
    fn pods_of_a_stateful_set_have_numbers() {
        let demo = scaled("prometheus-core", "StatefulSet", &[3, 2]);
        let names: Vec<_> = pods(&demo, "prometheus-core")
            .iter()
            .map(|p| p.resource_ref.name.as_str())
            .collect();
        assert_eq!(names, ["prometheus-core-0", "prometheus-core-1"]);
    }

    #[test]
    fn a_pod_without_a_free_gpu_waits() {
        let demo = scaled("transcribe", "Deployment", &[2]);
        let progressing = ("Progressing".into(), HealthStatus::Warning);
        assert_eq!(state(&demo, "Deployment", "transcribe"), progressing);
        let pods = pods(&demo, "transcribe");
        assert_eq!(pods[0].node_name.as_deref(), Some("k8s-gpu-01"));
        assert_eq!(
            (pods[1].node_name.as_ref(), pods[1].pod_ip.as_ref()),
            (None, None)
        );
        assert_eq!(pods[1].status_label, "Pending");

        // The new Pod gets the GPU of the deleted one, and the Pod that still waits goes first
        let mut demo = demo.clone();
        let running = pods[0].resource_ref.clone();
        demo.delete(&running);
        demo.scale(
            &named(&demo, "Deployment", "transcribe")
                .resource_ref
                .clone(),
            1,
        );
        let left = self::pods(&demo, "transcribe");
        assert_eq!((left.len(), is_ready(left[0])), (1, true));
    }

    #[test]
    fn deleting_takes_the_pods_along_and_a_controller_replaces_its_own() {
        let delete = |kind: &str, name: &str| {
            let mut demo = DemoCluster::primary();
            let target = named(&demo, kind, name).resource_ref.clone();
            demo.delete(&target);
            demo
        };
        let demo = delete("Deployment", "checkout-api");
        let left = demo.resources.iter().filter(|r| {
            matches!(
                r.resource_ref.kind.as_str(),
                "Deployment" | "ReplicaSet" | "Pod"
            ) && r.resource_ref.name.starts_with("checkout-api")
        });
        assert_eq!(left.count(), 0);

        for (kind, name, replaced) in [
            ("Pod", "checkout-api-6f9c8d-a1b2", 1),
            ("ReplicaSet", "checkout-api-6f9c8d", 2),
        ] {
            let demo = delete(kind, name);
            let pods = pods(&demo, "checkout-api");
            let new = pods.iter().filter(|p| p.resource_ref.uid.contains("new"));
            assert_eq!((pods.len(), new.count()), (2, replaced), "{kind}");
            assert_eq!(
                named(&demo, "Deployment", "checkout-api").replicas_ready,
                Some(2)
            );
            named(&demo, "ReplicaSet", "checkout-api-6f9c8d");
        }
        let alone = delete("Pod", "shared-echo-0");
        assert!(pods(&alone, "shared-echo").is_empty());
        let demo = delete("ConfigMap", "checkout-config");
        assert_eq!(
            demo.resources.len() + 1,
            DemoCluster::primary().resources.len()
        );
    }
}
