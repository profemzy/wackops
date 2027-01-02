//! Reads the queues of Kueue and what waits in them. Its versions v1beta1 and v1beta2 differ little.

use crate::gpu::{condition, is_gpu_resource, pod_requests, whole_number};
use serde_json::Value;
use std::collections::BTreeMap;
use wackops_domain::{GpuCounts, GpuFacts, HealthStatus, QueueFacts, QueueQuota, QueuedFacts};

type Status = (&'static str, HealthStatus, Option<GpuFacts>);

fn list<'a>(value: &'a Value, pointer: &str) -> impl Iterator<Item = &'a Value> + use<'a> {
    let found = value.pointer(pointer).and_then(Value::as_array);
    found.into_iter().flatten()
}

fn count(value: Option<&Value>) -> Option<i64> {
    whole_number(value?)
}

fn field<'a>(data: &'a Value, name: &str, field: &str) -> Option<&'a str> {
    condition(data, name)?.get(field)?.as_str()
}

fn is(data: &Value, name: &str, status: &str) -> bool {
    field(data, name, "status") == Some(status)
}

/// What a condition says, unless it is true.
fn message(data: &Value, name: &str) -> Option<String> {
    let found = condition(data, name).filter(|_| !is(data, name, "True"))?;
    let mut texts = ["message", "reason"].into_iter();
    texts
        .find_map(|field| found.get(field)?.as_str().filter(|text| !text.is_empty()))
        .map(String::from)
}

pub fn cluster_queue(data: &Value) -> Status {
    let text = |pointer| data.pointer(pointer).and_then(Value::as_str);
    // One value that cannot be read makes the sum unknown
    let mut quotas: BTreeMap<String, Option<i64>> = BTreeMap::new();
    for flavor in list(data, "/spec/resourceGroups").flat_map(|group| list(group, "/flavors")) {
        for resource in list(flavor, "/resources") {
            let name = resource.get("name").and_then(Value::as_str);
            if let Some(name) = name.filter(|name| is_gpu_resource(name)) {
                let sum = quotas.entry(name.into()).or_insert(Some(0));
                let quota = count(resource.get("nominalQuota"));
                *sum = sum.zip(quota).map(|(sum, quota)| sum + quota);
            }
        }
    }
    let usage = |name: &str, read: fn(&Value) -> Option<i64>| -> Option<i64> {
        let flavors = list(data, "/status/flavorsUsage");
        let resources = flavors.flat_map(|flavor| list(flavor, "/resources"));
        let own = resources.filter(|r| r.get("name").and_then(Value::as_str) == Some(name));
        let mut counts = own.map(read).peekable();
        counts.peek()?;
        counts.sum()
    };
    let quotas = quotas
        .into_iter()
        .map(|(resource, quota)| QueueQuota {
            used: usage(&resource, |r| count(r.get("total"))),
            borrowed: usage(&resource, |r| match r.get("borrowed") {
                None => Some(0),
                borrowed => count(borrowed),
            }),
            resource,
            quota,
        })
        .collect();
    let (label, health) = queue_status(data);
    let facts = QueueFacts {
        quotas,
        cohort: text("/spec/cohortName")
            .or(text("/spec/cohort"))
            .filter(|cohort| !cohort.is_empty())
            .map(String::from),
        waiting: count(data.pointer("/status/pendingWorkloads")),
        admitted: count(data.pointer("/status/admittedWorkloads")),
        problem: message(data, "Active"),
    };
    (label, health, Some(GpuFacts::Queue(facts)))
}

pub fn local_queue(data: &Value) -> Status {
    let (label, health) = queue_status(data);
    let target = data.pointer("/spec/clusterQueue").and_then(Value::as_str);
    let facts = target.map(|name| GpuFacts::LocalQueue(name.into()));
    (label, health, facts)
}

/// Of a ClusterQueue or a LocalQueue.
fn queue_status(data: &Value) -> (&'static str, HealthStatus) {
    let policy = data.pointer("/spec/stopPolicy").and_then(Value::as_str);
    if matches!(policy, Some("Hold" | "HoldAndDrain")) {
        // Someone stopped it on purpose
        ("Stopped", HealthStatus::Info)
    } else if is(data, "Active", "True") {
        ("Active", HealthStatus::Healthy)
    } else if is(data, "Active", "False") {
        let health = match field(data, "Active", "reason") {
            // Perhaps someone stopped the ClusterQueue on purpose. That one tells
            Some("ClusterQueueIsInactive") => HealthStatus::Warning,
            _ => HealthStatus::Danger,
        };
        ("Not Active", health)
    } else {
        ("Unknown", HealthStatus::Unknown)
    }
}

/// Name, state and message of an admission check, unless it is ready.
fn open_check(check: &Value) -> Option<String> {
    let text = |field: &str| check.get(field)?.as_str().filter(|text| !text.is_empty());
    let state = text("state").unwrap_or("Unknown");
    if state == "Ready" {
        return None;
    }
    let name = text("name")?;
    Some(match text("message") {
        Some(message) => format!("{name} ({state}, {})", message.trim_end_matches('.')),
        None => format!("{name} ({state})"),
    })
}

pub fn workload(data: &Value) -> Status {
    let is_true = |name| is(data, name, "True");
    if is_true("Finished") {
        let (label, health) = match field(data, "Finished", "reason") {
            Some("Succeeded") => ("Finished", HealthStatus::Healthy),
            Some("Failed") => ("Failed", HealthStatus::Danger),
            // It ended, but this does not say how
            _ => ("Finished", HealthStatus::Info),
        };
        return (label, health, None);
    }
    if data.pointer("/spec/active") == Some(&Value::Bool(false)) {
        return ("Deactivated", HealthStatus::Info, None);
    }
    if is_true("Admitted") {
        return ("Admitted", HealthStatus::Healthy, None);
    }
    let has_quota = is_true("QuotaReserved");
    let reason = match has_quota {
        true => {
            let open: Vec<String> = list(data, "/status/admissionChecks")
                .filter_map(open_check)
                .collect();
            Some(match open.is_empty() {
                true => "Its quota is reserved, but Kueue has not admitted it yet.".into(),
                false => format!(
                    "Its quota is reserved. Admission checks that are not ready: {}.",
                    open.join("; ")
                ),
            })
        }
        false => message(data, "QuotaReserved").or(message(data, "Admitted")),
    };
    let mut requests = GpuCounts::new();
    for set in list(data, "/spec/podSets") {
        let pods = count(set.get("count")).unwrap_or(1);
        for (name, each) in
            pod_requests(set.get("template").unwrap_or(&Value::Null), is_gpu_resource)
        {
            *requests.entry(name).or_default() += each * pods;
        }
    }
    let label = match has_quota {
        true => "Quota Reserved",
        false => "Pending",
    };
    let queue = data.pointer("/spec/queueName").and_then(Value::as_str);
    let facts = QueuedFacts {
        requests,
        queue: queue.map(String::from),
        reason,
    };
    (label, HealthStatus::Warning, Some(GpuFacts::Queued(facts)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn queue(spec: Value, status: Value) -> (&'static str, HealthStatus, QueueFacts) {
        match cluster_queue(&json!({ "spec": spec, "status": status })) {
            (label, health, Some(GpuFacts::Queue(facts))) => (label, health, facts),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn adds_the_flavors_of_a_queue_together() {
        let flavor = |name: &str, gpus: Value| {
            json!({ "name": name, "resources": [
                { "name": "cpu", "nominalQuota": "64" }, { "name": "nvidia.com/gpu", "nominalQuota": gpus }
            ] })
        };
        let used = |name: &str, total: &str, borrowed: &str| {
            json!({ "name": name, "resources": [
                { "name": "cpu", "total": "9", "borrowed": "0" },
                { "name": "nvidia.com/gpu", "total": total, "borrowed": borrowed }
            ] })
        };
        let groups = json!([{ "flavors": [flavor("a100", json!("4")), flavor("l4", json!(2))] }]);
        let (label, health, facts) = queue(
            json!({ "resourceGroups": groups, "cohortName": "research" }),
            json!({
                "flavorsUsage": [used("a100", "5", "1"), used("l4", "1", "0")],
                "pendingWorkloads": 3, "admittedWorkloads": 2,
                "conditions": [{ "type": "Active", "status": "True", "message": "Can admit new workloads" }]
            }),
        );
        assert_eq!((label, health), ("Active", HealthStatus::Healthy));
        let quota = |used, borrowed| QueueQuota {
            resource: "nvidia.com/gpu".into(),
            quota: Some(6),
            used,
            borrowed,
        };
        assert_eq!(facts.quotas, [quota(Some(6), Some(1))]);
        assert_eq!(facts.cohort.as_deref(), Some("research"));
        assert_eq!((facts.waiting, facts.admitted), (Some(3), Some(2)));
        assert_eq!(facts.problem, None);

        // Before Kueue reports anything, and with the old name of the cohort
        let (label, _, facts) = queue(
            json!({ "resourceGroups": groups, "cohort": "old" }),
            json!({}),
        );
        assert_eq!(label, "Unknown");
        assert_eq!(facts.quotas, [quota(None, None)]);
        assert_eq!(
            (facts.cohort.as_deref(), facts.waiting),
            (Some("old"), None)
        );

        // Flavors in groups of their own, and a name that is empty
        let groups = json!([
            { "flavors": [flavor("a100", json!("1k"))] },
            { "flavors": [flavor("l4", json!("512"))] }
        ]);
        let usage = json!({ "flavorsUsage": [used("a100", "1k", "0"), used("l4", "100", "0")] });
        let (_, _, facts) = queue(json!({ "resourceGroups": groups, "cohortName": "" }), usage);
        assert_eq!(
            facts.quotas,
            [QueueQuota {
                resource: "nvidia.com/gpu".into(),
                quota: Some(1512),
                used: Some(1100),
                borrowed: Some(0),
            }]
        );
        assert_eq!(facts.cohort, None);
    }

    #[test]
    fn a_number_that_cannot_be_read_makes_the_sum_unknown() {
        let gpus = |fields: Value| {
            let mut resource = fields;
            resource["name"] = json!("nvidia.com/gpu");
            json!({ "resources": [resource] })
        };
        let (_, _, facts) = queue(
            json!({ "resourceGroups": [{ "flavors": [
                gpus(json!({ "nominalQuota": "many" })), gpus(json!({ "nominalQuota": "8" }))
            ] }] }),
            json!({ "flavorsUsage": [
                gpus(json!({ "total": "3", "borrowed": "?" })), gpus(json!({ "borrowed": "1" }))
            ] }),
        );
        let quota = &facts.quotas[0];
        assert_eq!(
            (quota.quota, quota.used, quota.borrowed),
            (None, None, None)
        );

        // Kueue may leave the field out if nothing is borrowed
        let (_, _, facts) = queue(
            json!({ "resourceGroups": [{ "flavors": [gpus(json!({ "nominalQuota": "8" }))] }] }),
            json!({ "flavorsUsage": [gpus(json!({ "total": "3" }))] }),
        );
        let quota = &facts.quotas[0];
        assert_eq!((quota.used, quota.borrowed), (Some(3), Some(0)));
    }

    #[test]
    fn says_why_a_queue_admits_nothing() {
        let inactive = json!({ "conditions": [
            { "type": "Active", "status": "False", "reason": "FlavorNotFound", "message": "no flavor a100" }
        ] });
        let (label, health, facts) = queue(json!({ "stopPolicy": "None" }), inactive.clone());
        assert_eq!((label, health), ("Not Active", HealthStatus::Danger));
        assert_eq!(facts.problem.as_deref(), Some("no flavor a100"));
        for policy in ["Hold", "HoldAndDrain"] {
            let (label, health, _) = queue(json!({ "stopPolicy": policy }), inactive.clone());
            assert_eq!((label, health), ("Stopped", HealthStatus::Info));
        }
        let (label, health, facts) = local_queue(&json!({
            "spec": { "clusterQueue": "research" },
            "status": { "conditions": [
                { "type": "Active", "status": "False", "reason": "ClusterQueueIsInactive" }
            ] }
        }));
        assert_eq!((label, health), ("Not Active", HealthStatus::Warning));
        assert_eq!(facts, Some(GpuFacts::LocalQueue("research".into())));
    }

    #[test]
    fn a_failed_workload_does_not_look_fine() {
        for (reason, label, health) in [
            ("Succeeded", "Finished", HealthStatus::Healthy),
            ("Failed", "Failed", HealthStatus::Danger),
            ("OutOfSync", "Finished", HealthStatus::Info),
        ] {
            let finished = json!({ "type": "Finished", "status": "True", "reason": reason });
            let read = workload(&json!({ "status": { "conditions": [finished] } }));
            assert_eq!(read, (label, health, None), "{reason}");
        }
    }

    #[test]
    fn reads_what_a_workload_waits_for() {
        let container = json!({ "resources": { "requests": { "nvidia.com/gpu": "2" } } });
        let template = json!({ "spec": { "containers": [container] } });
        let read = |active: bool, status: Value| {
            workload(&json!({
                "spec": { "queueName": "team-a", "active": active, "podSets": [
                    { "name": "main", "count": 3, "template": template }, { "name": "extra", "template": template }
                ] },
                "status": status
            }))
        };
        let conditions = |all: &[(&str, &str)]| {
            let all = all.iter().map(|(name, status)| {
                json!({ "type": name, "status": status, "reason": "Why", "message": format!("about {name}") })
            });
            json!({ "conditions": all.collect::<Vec<_>>() })
        };
        for (active, all, expected) in [
            (
                true,
                vec![("Admitted", "True"), ("Finished", "True")],
                "Finished",
            ),
            (false, vec![("QuotaReserved", "False")], "Deactivated"),
            (
                true,
                vec![("QuotaReserved", "True"), ("Admitted", "True")],
                "Admitted",
            ),
        ] {
            let (label, _, facts) = read(active, conditions(&all));
            assert_eq!((label, facts), (expected, None));
        }
        let waits = |status: Value| match read(true, status) {
            (label, HealthStatus::Warning, Some(GpuFacts::Queued(facts))) => {
                assert_eq!(facts.requests["nvidia.com/gpu"], 8);
                assert_eq!(facts.queue.as_deref(), Some("team-a"));
                (label, facts.reason.unwrap_or_default())
            }
            other => panic!("{other:?}"),
        };
        let about = |name: &str| format!("about {name}");
        assert_eq!(waits(json!({})), ("Pending", String::new()));
        let evicted = conditions(&[
            ("Evicted", "True"),
            ("QuotaReserved", "False"),
            ("Admitted", "False"),
        ]);
        assert_eq!(waits(evicted), ("Pending", about("QuotaReserved")));
        let not_admitted = conditions(&[("Admitted", "False")]);
        assert_eq!(waits(not_admitted), ("Pending", about("Admitted")));
        let mut checked = conditions(&[("QuotaReserved", "True")]);
        let (label, reason) = waits(checked.clone());
        assert_eq!(label, "Quota Reserved");
        assert!(reason.contains("has not admitted it yet"), "{reason}");
        checked["admissionChecks"] = json!([
            { "name": "budget", "state": "Ready" }, { "name": "provisioning", "state": "Pending" },
            { "name": "zone", "state": "Rejected", "message": "no nodes." }
        ]);
        let reason = waits(checked).1;
        assert!(
            reason.ends_with("not ready: provisioning (Pending); zone (Rejected, no nodes)."),
            "{reason}"
        );
    }
}
