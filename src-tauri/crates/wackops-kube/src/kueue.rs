//! Reads the queues of Kueue and what waits in them. Its versions v1beta1 and v1beta2 differ little.

use crate::gpu::{condition, is_gpu_resource, pod_requests};
use serde_json::Value;
use std::collections::BTreeMap;
use wackops_domain::{GpuCounts, GpuFacts, HealthStatus, QueueFacts, QueueQuota, QueuedFacts};

type Status = (&'static str, HealthStatus, Option<GpuFacts>);

fn list<'a>(value: &'a Value, pointer: &str) -> impl Iterator<Item = &'a Value> + use<'a> {
    let found = value.pointer(pointer).and_then(Value::as_array);
    found.into_iter().flatten()
}

fn count(value: Option<&Value>) -> Option<i64> {
    let value = value?;
    value.as_i64().or_else(|| value.as_str()?.parse().ok())
}

fn is(data: &Value, name: &str, status: &str) -> bool {
    condition(data, name).and_then(|c| c.get("status")?.as_str()) == Some(status)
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
    let mut quotas: BTreeMap<String, i64> = BTreeMap::new();
    for flavor in list(data, "/spec/resourceGroups").flat_map(|group| list(group, "/flavors")) {
        for resource in list(flavor, "/resources") {
            let name = resource.get("name").and_then(Value::as_str);
            if let Some(name) = name.filter(|name| is_gpu_resource(name)) {
                *quotas.entry(name.into()).or_default() +=
                    count(resource.get("nominalQuota")).unwrap_or(0);
            }
        }
    }
    let usage = |name: &str, field: &str| {
        let flavors = list(data, "/status/flavorsUsage");
        let resources = flavors.flat_map(|flavor| list(flavor, "/resources"));
        let own = resources.filter(|r| r.get("name").and_then(Value::as_str) == Some(name));
        let counts: Vec<i64> = own.filter_map(|r| count(r.get(field))).collect();
        (!counts.is_empty()).then(|| counts.iter().sum())
    };
    let quotas = quotas
        .into_iter()
        .map(|(resource, quota)| QueueQuota {
            used: usage(&resource, "total"),
            borrowed: usage(&resource, "borrowed").unwrap_or(0),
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

/// Of a ClusterQueue or a LocalQueue.
pub fn queue_status(data: &Value) -> (&'static str, HealthStatus) {
    let policy = data.pointer("/spec/stopPolicy").and_then(Value::as_str);
    if matches!(policy, Some("Hold" | "HoldAndDrain")) {
        // Someone stopped it on purpose
        ("Stopped", HealthStatus::Info)
    } else if is(data, "Active", "True") {
        ("Active", HealthStatus::Healthy)
    } else if is(data, "Active", "False") {
        ("Not Active", HealthStatus::Danger)
    } else {
        ("Unknown", HealthStatus::Unknown)
    }
}

pub fn workload(data: &Value) -> Status {
    let is_true = |name| is(data, name, "True");
    if is_true("Finished") {
        return ("Finished", HealthStatus::Healthy, None);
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
            let checks = list(data, "/status/admissionChecks");
            let open = checks.filter(|c| c.get("state").and_then(Value::as_str) != Some("Ready"));
            let names: Vec<&str> = open.filter_map(|c| c.get("name")?.as_str()).collect();
            Some(match names.is_empty() {
                true => "Its quota is reserved, but Kueue has not admitted it yet.".into(),
                false => format!("Its quota is reserved. It waits for: {}.", names.join(", ")),
            })
        }
        false => message(data, "QuotaReserved").or(message(data, "Admitted")),
    };
    let mut requests = GpuCounts::new();
    for set in list(data, "/spec/podSets") {
        let pods = count(set.get("count")).unwrap_or(1);
        for (name, each) in pod_requests(set.get("template").unwrap_or(&Value::Null)) {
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
            quota: 6,
            used,
            borrowed,
        };
        assert_eq!(facts.quotas, [quota(Some(6), 1)]);
        assert_eq!(facts.cohort.as_deref(), Some("research"));
        assert_eq!((facts.waiting, facts.admitted), (Some(3), Some(2)));
        assert_eq!(facts.problem, None);

        // Before Kueue reports anything, and with the old name of the cohort
        let (label, _, facts) = queue(
            json!({ "resourceGroups": groups, "cohort": "old" }),
            json!({}),
        );
        assert_eq!(label, "Unknown");
        assert_eq!(facts.quotas, [quota(None, 0)]);
        assert_eq!(
            (facts.cohort.as_deref(), facts.waiting),
            (Some("old"), None)
        );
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
        let mut checked = conditions(&[("QuotaReserved", "True")]);
        let (label, reason) = waits(checked.clone());
        assert_eq!(label, "Quota Reserved");
        assert!(reason.contains("has not admitted it yet"), "{reason}");
        checked["admissionChecks"] = json!([
            { "name": "budget", "state": "Ready" }, { "name": "provisioning", "state": "Pending" }
        ]);
        assert!(waits(checked).1.ends_with("It waits for: provisioning."));
    }
}
