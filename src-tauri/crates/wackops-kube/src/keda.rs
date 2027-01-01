//! Reads what a KEDA ScaledObject does.

use crate::gpu::condition;
use serde_json::Value;
use std::collections::BTreeMap;
use wackops_domain::{HealthStatus, ScalerFacts, ScalerState};

pub fn scaler_facts(data: &Value, annotations: &BTreeMap<String, String>) -> ScalerFacts {
    let status = |name| condition(data, name).and_then(|c| c.get("status")?.as_str());
    let count = |field: &str| data.pointer(&format!("/spec/{field}"))?.as_i64();
    let paused_at = annotations.get("autoscaling.keda.sh/paused-replicas");
    // KEDA takes every text that does not mean "false" as "true"
    let paused = annotations
        .get("autoscaling.keda.sh/paused")
        .is_some_and(|text| {
            !matches!(text.as_str(), "0" | "f" | "F" | "false" | "False" | "FALSE")
        });
    let state = if paused || paused_at.is_some() || status("Paused") == Some("True") {
        ScalerState::Paused
    } else if status("Ready") == Some("False") {
        ScalerState::NotReady
    } else if status("Fallback") == Some("True") {
        ScalerState::Fallback
    } else {
        match status("Active") {
            Some("True") => ScalerState::Active,
            Some("False") => ScalerState::Idle,
            _ => ScalerState::Unknown,
        }
    };
    let problem = ["message", "reason"].into_iter().find_map(|field| {
        let text = condition(data, "Ready")?.get(field)?.as_str()?;
        (!text.is_empty()).then(|| text.to_string())
    });
    let triggers = data.pointer("/spec/triggers").and_then(Value::as_array);
    let mut types: Vec<String> = Vec::new();
    for trigger in triggers.into_iter().flatten() {
        let known = trigger.get("type").and_then(Value::as_str);
        types.extend(
            known
                .filter(|t| !types.iter().any(|k| k == t))
                .map(String::from),
        );
    }
    ScalerFacts {
        min: count("idleReplicaCount")
            .or(count("minReplicaCount"))
            .unwrap_or(0),
        max: count("maxReplicaCount").unwrap_or(100),
        state,
        paused_at: paused_at.and_then(|n| n.parse().ok()),
        problem: problem.filter(|_| state == ScalerState::NotReady),
        triggers: types,
    }
}

pub fn scaler_status(state: ScalerState) -> (&'static str, HealthStatus) {
    match state {
        ScalerState::Active => ("Active", HealthStatus::Healthy),
        ScalerState::Idle => ("Idle", HealthStatus::Info),
        ScalerState::Paused => ("Paused", HealthStatus::Info),
        ScalerState::Fallback => ("Fallback", HealthStatus::Warning),
        ScalerState::NotReady => ("Not Ready", HealthStatus::Danger),
        ScalerState::Unknown => ("Unknown", HealthStatus::Unknown),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn read(spec: Value, conditions: &[(&str, &str)], annotations: &[(&str, &str)]) -> ScalerFacts {
        let conditions: Vec<Value> = conditions
            .iter()
            .map(|(name, status)| json!({ "type": name, "status": status, "reason": "Why", "message": "" }))
            .collect();
        let annotations = annotations
            .iter()
            .map(|(name, value)| (format!("autoscaling.keda.sh/{name}"), value.to_string()))
            .collect();
        let data = json!({ "spec": spec, "status": { "conditions": conditions } });
        scaler_facts(&data, &annotations)
    }

    #[test]
    fn reads_what_keda_does_now() {
        use ScalerState::*;
        let ready = ("Ready", "True");
        for (conditions, expected) in [
            (vec![ready, ("Active", "True")], Active),
            (vec![ready, ("Active", "False"), ("Paused", "False")], Idle),
            (vec![ready, ("Active", "Unknown")], Unknown),
            (vec![], Unknown),
            (
                vec![ready, ("Active", "True"), ("Fallback", "True")],
                Fallback,
            ),
            (
                vec![("Ready", "False"), ("Active", "True"), ("Fallback", "True")],
                NotReady,
            ),
            (vec![("Ready", "False"), ("Paused", "True")], Paused),
        ] {
            let found = read(json!({}), &conditions, &[]);
            assert_eq!(found.state, expected, "{conditions:?}");
            let problem = (expected == NotReady).then(|| "Why".to_string());
            assert_eq!(found.problem, problem, "{conditions:?}");
        }
        for (annotation, state, paused_at) in [
            (("paused", "true"), Paused, None),
            (("paused", "yes"), Paused, None),
            (("paused", "false"), Active, None),
            (("paused-replicas", "2"), Paused, Some(2)),
            (("paused-scale-in", "true"), Active, None),
        ] {
            let found = read(json!({}), &[ready, ("Active", "True")], &[annotation]);
            assert_eq!(
                (found.state, found.paused_at),
                (state, paused_at),
                "{annotation:?}"
            );
        }
    }

    #[test]
    fn reads_the_range_and_the_triggers() {
        let range = |spec| {
            let found = read(spec, &[], &[]);
            (found.min, found.max)
        };
        assert_eq!(range(json!({})), (0, 100));
        assert_eq!(
            range(json!({ "minReplicaCount": 1, "maxReplicaCount": 4 })),
            (1, 4)
        );
        let idle = json!({ "minReplicaCount": 2, "maxReplicaCount": 4, "idleReplicaCount": 0 });
        assert_eq!(range(idle), (0, 4));
        let triggers =
            json!([{ "type": "prometheus" }, { "type": "cron" }, { "type": "prometheus" }]);
        let found = read(json!({ "triggers": triggers }), &[], &[]);
        assert_eq!(found.triggers, ["prometheus", "cron"]);
    }
}
