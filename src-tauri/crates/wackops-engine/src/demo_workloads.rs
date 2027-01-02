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

/// The number at the end of the name of a Pod of a StatefulSet.
fn number_of(pod: &ResourceSummary) -> Option<u32> {
    pod.resource_ref.name.rsplit_once('-')?.1.parse().ok()
}

fn is_same(a: &ResourceRef, b: &ResourceRef) -> bool {
    a.kind == b.kind && a.name == b.name && a.namespace == b.namespace
}

impl DemoCluster {
    /// Scaling a ReplicaSet of a Deployment changes nothing, because the Deployment sets it back.
    pub fn scale(&mut self, target: &ResourceRef, wanted: i32) {
        if let Some(uid) = self.uid_of(target)
            && self.root_of(&uid) == uid
        {
            self.run_pods(&uid, wanted);
            self.settle();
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
        let workload = self.resources.iter().find(|r| r.resource_ref.uid == root);
        if let Some(wanted) = workload.and_then(|r| r.replicas_desired) {
            self.run_pods(&root, wanted);
        }
        self.settle();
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
        let family = self.family(workload);
        let (mut pods, mut has_numbers) = (Vec::new(), false);
        for object in &mut self.resources {
            if !family.contains(&object.resource_ref.uid) {
                continue;
            }
            if object.resource_ref.kind == "Pod" {
                pods.push(&*object);
            } else {
                object.replicas_desired = Some(wanted);
                has_numbers |= object.resource_ref.kind == "StatefulSet";
            }
        }
        if has_numbers {
            pods.sort_by_key(|pod| number_of(pod));
        } else {
            // A ReplicaSet stops the Pods that are not ready first, then the newest ones
            pods.sort_by_key(|pod| !is_ready(pod));
        }
        let extra = pods.iter().skip(wanted as usize);
        let extra: HashSet<_> = extra.map(|pod| pod.resource_ref.uid.clone()).collect();
        let missing = (wanted as usize).saturating_sub(pods.len());
        self.resources
            .retain(|r| !extra.contains(&r.resource_ref.uid));
        for _ in 0..missing {
            if let Some(pod) = self.new_pod(workload) {
                self.resources.push(pod);
            }
        }
    }

    /// What the scheduler and the controllers do after a change.
    fn settle(&mut self) {
        for index in 0..self.resources.len() {
            let pod = &self.resources[index];
            if pod.resource_ref.kind != "Pod" || pod.status_label != "Pending" {
                continue;
            }
            let template = self.pod_templates.get(&self.root_of(&pod.resource_ref.uid));
            if let Some(template) = template.filter(|t| self.has_gpus_for(&t.placed)) {
                self.resources[index] = ResourceSummary {
                    resource_ref: pod.resource_ref.clone(),
                    created_at: pod.created_at,
                    age_seconds: pod.age_seconds,
                    ..template.placed.clone()
                };
            }
        }
        for workload in self.pod_templates.keys().cloned().collect::<Vec<_>>() {
            self.count_pods(&workload);
        }
    }

    fn count_pods(&mut self, workload: &str) {
        let family = self.family(workload);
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
            let wanted = workload.replicas_desired.unwrap_or(0);
            workload.replicas_ready = Some(ready);
            workload.replicas_available = workload.replicas_available.map(|_| ready);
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
        let deployment = named(&demo, "Deployment", "checkout-api");
        assert_eq!(
            (deployment.replicas_available, deployment.replicas_updated),
            (Some(40), Some(40))
        );
        let all = pods(&demo, "checkout-api");
        let addresses: HashSet<_> = all.iter().map(|pod| &pod.pod_ip).collect();
        assert_eq!(addresses.len(), 40);
        assert!(all.iter().all(|pod| pod.age_seconds == Some(0)));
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
        let deployment = named(&demo, "Deployment", "ledger-worker");
        assert_eq!(
            (deployment.replicas_available, deployment.replicas_updated),
            (Some(0), Some(2))
        );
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
    fn a_stateful_set_keeps_the_lowest_numbers() {
        let mut demo = scaled("prometheus-core", "StatefulSet", &[3]);
        demo.delete(
            &named(&demo, "Pod", "prometheus-core-0")
                .resource_ref
                .clone(),
        );
        demo.scale(
            &named(&demo, "StatefulSet", "prometheus-core")
                .resource_ref
                .clone(),
            1,
        );
        let left = pods(&demo, "prometheus-core");
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].resource_ref.name, "prometheus-core-0");
    }

    #[test]
    fn a_deployment_sets_its_replica_set_back() {
        let mut demo = DemoCluster::primary();
        let set = named(&demo, "ReplicaSet", "checkout-api-6f9c8d")
            .resource_ref
            .clone();
        demo.scale(&set, 5);
        assert_eq!(pods(&demo, "checkout-api").len(), 2);
        assert_eq!(
            named(&demo, "ReplicaSet", "checkout-api-6f9c8d").replicas_desired,
            Some(2)
        );
    }

    #[test]
    fn a_waiting_pod_gets_a_gpu_that_becomes_free() {
        let gpu = |demo: &DemoCluster| {
            let readings = demo.gpu_readings();
            let pods = readings[0].gpus.iter().map(|gpu| gpu.pods.first().cloned());
            pods.map(|pod| {
                pod.map(|p| p.split('/').nth(1).unwrap()[..6].to_string())
                    .unwrap_or_default()
            })
            .collect::<Vec<_>>()
            .join(",")
        };
        let mut demo = scaled("transcribe", "Deployment", &[2]);
        assert_eq!(gpu(&demo), "chat-7,chat-7,embedd,transc");
        let waiting = pods(&demo, "transcribe")[1].clone();
        assert!(waiting.node_name.is_none());
        let other = pods(&demo, "embeddings")[0].resource_ref.clone();
        demo.delete(&other);
        let placed = named(&demo, "Pod", &waiting.resource_ref.name);
        assert!(is_ready(placed));
        assert_eq!(placed.resource_ref, waiting.resource_ref);
        assert_eq!(placed.created_at, waiting.created_at);
        let healthy = ("Healthy".into(), HealthStatus::Healthy);
        assert_eq!(state(&demo, "Deployment", "transcribe"), healthy);
        assert_eq!(gpu(&demo), "chat-7,chat-7,transc,transc");

        // The job needs all four
        for name in ["chat-70b", "transcribe"] {
            assert!(!is_ready(pods(&demo, "finetune")[0]));
            match name {
                "transcribe" => {
                    demo.scale(&named(&demo, "Deployment", name).resource_ref.clone(), 0)
                }
                _ => demo.delete(&pods(&demo, name)[0].resource_ref.clone()),
            }
        }
        assert!(is_ready(pods(&demo, "finetune")[0]));
        assert_eq!(gpu(&demo), "finetu,finetu,finetu,finetu");
    }

    #[tokio::test]
    async fn an_incident_ends_with_its_pod() {
        let engine = crate::WackOpsEngine::new_for_test();
        engine.enable_demo_mode().await;
        let context_id = wackops_domain::ContextId::new(crate::demo::DEMO_CTX_PRIMARY);
        let (generation, _, _) = engine.select_context(context_id.clone()).await;
        let about_worker = async || {
            let scope = wackops_domain::NamespaceScope::AllNamespaces;
            let report = engine.get_incidents(&context_id, generation, &scope).await;
            let found = report.data.unwrap().findings;
            found
                .iter()
                .filter(|f| {
                    f.category == wackops_domain::FindingCategory::Incident
                        && f.title.contains("ledger-worker-7c4d9")
                })
                .count()
        };
        assert!(about_worker().await > 0);
        let mut demos = engine.demo_clusters.write().await;
        let demo = demos.get_mut(&context_id).unwrap();
        demo.scale(
            &named(demo, "Deployment", "ledger-worker")
                .resource_ref
                .clone(),
            0,
        );
        drop(demos);
        assert_eq!(about_worker().await, 0);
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

        // The new Pod gets the GPU of the deleted one. The Pod that still waits goes first.
        let waiting = pods[1].resource_ref.uid.clone();
        let running = pods[0].resource_ref.clone();
        let mut demo = demo.clone();
        demo.delete(&running);
        let deployment = named(&demo, "Deployment", "transcribe")
            .resource_ref
            .clone();
        demo.scale(&deployment, 1);
        let left = self::pods(&demo, "transcribe");
        assert_eq!(left.len(), 1);
        assert!(is_ready(left[0]) && left[0].resource_ref.uid != waiting);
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
