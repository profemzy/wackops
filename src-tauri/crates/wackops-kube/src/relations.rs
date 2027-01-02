//! Reads the fields that tell what a change of an object does to other objects.

use crate::access::access_facts;
use crate::projection::str_at;
use kube::api::DynamicObject;
use serde_json::Value;
use wackops_domain::{Relations, Rollout, Use, UseKind};

pub fn relations(api_version: &str, kind: &str, object: &DynamicObject) -> Relations {
    let data = &object.data;
    let group = api_version.split_once('/').map_or("", |(group, _)| group);
    let pod_spec = match (group, kind) {
        ("", "Pod") => data.get("spec"),
        ("apps", _) | ("batch", "Job") => data.pointer("/spec/template/spec"),
        ("batch", "CronJob") => data.pointer("/spec/jobTemplate/spec/template/spec"),
        _ => None,
    };
    let mut uses = pod_spec.map(uses_of_pod).unwrap_or_default();
    if (group, kind) == ("networking.k8s.io", "Ingress") {
        for tls in list(&data["spec"], "tls") {
            add(
                &mut uses,
                "Secret",
                tls["secretName"].as_str(),
                UseKind::Other,
            );
        }
    }
    // KEDA scales a Deployment if no kind is set
    let (is_scaler, default_kind) = match (group, kind) {
        ("autoscaling", "HorizontalPodAutoscaler") => (true, None),
        ("keda.sh", "ScaledObject") => (true, Some("Deployment".to_string())),
        _ => (false, None),
    };
    let owners = object.metadata.owner_references.iter().flatten();
    let mut controllers = owners.filter(|owner| owner.controller == Some(true));
    let target = |field| str_at(data, &["spec", "scaleTargetRef", field]).map(String::from);
    Relations {
        terminating: object.metadata.deletion_timestamp.is_some(),
        controller: controllers.next().map(|owner| owner.uid.clone()),
        rollout: if group == "apps" {
            rollout(data)
        } else {
            Rollout::Rolling
        },
        new_first_up_to: match group {
            "apps" => new_first_up_to(kind, data),
            _ => 0,
        },
        first_ordinal: data
            .pointer("/spec/ordinals/start")
            .and_then(Value::as_i64)
            .unwrap_or(0),
        scale_target: target("kind")
            .or(default_kind)
            .zip(target("name"))
            .filter(|_| is_scaler),
        uses,
        access: access_facts(api_version, kind, data),
    }
}

fn rollout(data: &Value) -> Rollout {
    let strategy = ["strategy", "updateStrategy"]
        .iter()
        .find_map(|field| str_at(data, &["spec", field, "type"]));
    let partition = data.pointer("/spec/updateStrategy/rollingUpdate/partition");
    if data.pointer("/spec/paused") == Some(&Value::Bool(true)) {
        Rollout::Paused
    } else if strategy == Some("OnDelete") {
        Rollout::OnDelete
    } else if strategy == Some("Recreate") {
        Rollout::Recreate
    } else if partition.and_then(Value::as_i64).is_some_and(|n| n > 0) {
        Rollout::Partial
    } else {
        Rollout::Rolling
    }
}

/// Up to how many replicas a Deployment may stop none before a new one is ready. Without a strategy
/// this is 3, because 25% of them is less than one Pod.
fn new_first_up_to(kind: &str, data: &Value) -> i64 {
    let limit = |field: &str| {
        let value = data.pointer(&format!("/spec/strategy/rollingUpdate/{field}"));
        let text = match value {
            Some(Value::String(text)) => text.clone(),
            Some(Value::Number(number)) => number.to_string(),
            _ => "25%".to_string(),
        };
        let percent = text.ends_with('%');
        (
            text.trim_end_matches('%').parse::<i64>().unwrap_or(0),
            percent,
        )
    };
    if kind != "Deployment" || rollout(data) != Rollout::Rolling || limit("maxSurge").0 == 0 {
        return 0;
    }
    match limit("maxUnavailable") {
        (0, _) => i64::MAX,
        (percent, true) => (99 / percent).max(0),
        (_, false) => 0,
    }
}

fn uses_of_pod(spec: &Value) -> Vec<Use> {
    let mut uses = Vec::new();
    for field in ["initContainers", "containers", "ephemeralContainers"] {
        for container in list(spec, field) {
            for from in list(container, "envFrom") {
                let name = |field: &str| from[field]["name"].as_str();
                add(
                    &mut uses,
                    "ConfigMap",
                    name("configMapRef"),
                    UseKind::AtStart,
                );
                add(&mut uses, "Secret", name("secretRef"), UseKind::AtStart);
            }
            for env in list(container, "env") {
                let name = |field: &str| env["valueFrom"][field]["name"].as_str();
                add(
                    &mut uses,
                    "ConfigMap",
                    name("configMapKeyRef"),
                    UseKind::AtStart,
                );
                add(&mut uses, "Secret", name("secretKeyRef"), UseKind::AtStart);
            }
        }
    }
    for volume in list(spec, "volumes") {
        let mounted = UseKind::Mounted;
        add(
            &mut uses,
            "ConfigMap",
            volume["configMap"]["name"].as_str(),
            mounted,
        );
        add(
            &mut uses,
            "Secret",
            volume["secret"]["secretName"].as_str(),
            mounted,
        );
        let claim = volume["persistentVolumeClaim"]["claimName"].as_str();
        add(&mut uses, "PersistentVolumeClaim", claim, mounted);
        for source in list(&volume["projected"], "sources") {
            add(
                &mut uses,
                "ConfigMap",
                source["configMap"]["name"].as_str(),
                mounted,
            );
            add(
                &mut uses,
                "Secret",
                source["secret"]["name"].as_str(),
                mounted,
            );
        }
    }
    for secret in list(spec, "imagePullSecrets") {
        add(&mut uses, "Secret", secret["name"].as_str(), UseKind::Other);
    }
    let account = spec["serviceAccountName"].as_str();
    add(&mut uses, "ServiceAccount", account, UseKind::Other);
    uses
}

fn list<'a>(value: &'a Value, field: &str) -> &'a [Value] {
    value[field].as_array().map_or(&[], Vec::as_slice)
}

fn add(uses: &mut Vec<Use>, kind: &str, name: Option<&str>, how: UseKind) {
    if let Some(name) = name {
        uses.push(Use {
            kind: kind.into(),
            name: name.into(),
            how,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn read(api_version: &str, kind: &str, spec: Value) -> Relations {
        let object = json!({ "metadata": { "name": "a" }, "spec": spec });
        relations(api_version, kind, &serde_json::from_value(object).unwrap())
    }

    #[test]
    fn finds_every_way_to_use_an_object() {
        let pod = json!({
            "serviceAccountName": "robot",
            "imagePullSecrets": [{ "name": "registry" }],
            "initContainers": [{ "envFrom": [{ "configMapRef": { "name": "c1" } }, { "secretRef": { "name": "s1" } }] }],
            "containers": [{ "env": [
                { "name": "A", "value": "plain" },
                { "name": "B", "valueFrom": { "configMapKeyRef": { "name": "c2", "key": "k" } } },
                { "name": "C", "valueFrom": { "secretKeyRef": { "name": "s2", "key": "k" } } }
            ] }],
            "volumes": [
                { "configMap": { "name": "c3" } }, { "secret": { "secretName": "s3" } },
                { "persistentVolumeClaim": { "claimName": "data" } }, { "emptyDir": {} },
                { "projected": { "sources": [{ "configMap": { "name": "c4" } }, { "secret": { "name": "s4" } }] } }
            ]
        });
        let expected = [
            ("ConfigMap", "c1", UseKind::AtStart),
            ("Secret", "s1", UseKind::AtStart),
            ("ConfigMap", "c2", UseKind::AtStart),
            ("Secret", "s2", UseKind::AtStart),
            ("ConfigMap", "c3", UseKind::Mounted),
            ("Secret", "s3", UseKind::Mounted),
            ("PersistentVolumeClaim", "data", UseKind::Mounted),
            ("ConfigMap", "c4", UseKind::Mounted),
            ("Secret", "s4", UseKind::Mounted),
            ("Secret", "registry", UseKind::Other),
            ("ServiceAccount", "robot", UseKind::Other),
        ];
        let template = json!({ "template": { "spec": pod } });
        for (api_version, kind, spec) in [
            ("v1", "Pod", pod.clone()),
            ("apps/v1", "Deployment", template.clone()),
            ("batch/v1", "Job", template.clone()),
            (
                "batch/v1",
                "CronJob",
                json!({ "jobTemplate": { "spec": template } }),
            ),
        ] {
            let found = read(api_version, kind, spec).uses;
            let found: Vec<_> = found.iter().map(|u| (&*u.kind, &*u.name, u.how)).collect();
            assert_eq!(found, expected, "{kind}");
        }
        let tls = read(
            "networking.k8s.io/v1",
            "Ingress",
            json!({ "tls": [{ "secretName": "cert" }] }),
        );
        assert_eq!(tls.uses[0].name, "cert");
    }

    #[test]
    fn knows_if_a_new_pod_starts_before_an_old_one_stops() {
        let rolling = |unavailable: Value, surge: Value| {
            json!({ "strategy": { "type": "RollingUpdate", "rollingUpdate": {
                "maxUnavailable": unavailable, "maxSurge": surge
            } } })
        };
        for (kind, spec, expected) in [
            ("Deployment", json!({}), 3),
            ("Deployment", rolling(json!(0), json!(1)), i64::MAX),
            ("Deployment", rolling(json!("0%"), json!("10%")), i64::MAX),
            ("Deployment", rolling(json!("30%"), json!(1)), 3),
            ("Deployment", rolling(json!("50%"), json!("50%")), 1),
            ("Deployment", rolling(json!("100%"), json!(1)), 0),
            ("Deployment", rolling(json!(1), json!(1)), 0),
            // If both come to 0, Kubernetes stops one Pod first
            ("Deployment", rolling(json!("25%"), json!(0)), 0),
            (
                "Deployment",
                json!({ "strategy": { "type": "Recreate" } }),
                0,
            ),
            ("StatefulSet", json!({}), 0),
            ("DaemonSet", json!({}), 0),
        ] {
            let found = read("apps/v1", kind, spec.clone()).new_first_up_to;
            assert_eq!(found, expected, "{kind} {spec}");
        }
    }

    #[test]
    fn reads_how_a_workload_replaces_its_pods() {
        for (spec, expected) in [
            (json!({}), Rollout::Rolling),
            (
                json!({ "strategy": { "type": "Recreate" } }),
                Rollout::Recreate,
            ),
            (
                json!({ "strategy": { "type": "Recreate" }, "paused": true }),
                Rollout::Paused,
            ),
            (
                json!({ "updateStrategy": { "type": "OnDelete" } }),
                Rollout::OnDelete,
            ),
            (
                json!({ "updateStrategy": { "type": "RollingUpdate", "rollingUpdate": { "partition": 2 } } }),
                Rollout::Partial,
            ),
        ] {
            assert_eq!(read("apps/v1", "Deployment", spec).rollout, expected);
        }
    }

    #[test]
    fn tells_the_controller_from_other_owners() {
        let owner = |uid: &str, controller: bool| json!({ "apiVersion": "v1", "kind": "A", "name": "a", "uid": uid, "controller": controller });
        let read = |owners: Value| {
            let object = json!({ "metadata": { "name": "a", "ownerReferences": owners } });
            relations("v1", "Pod", &serde_json::from_value(object).unwrap()).controller
        };
        let both = json!([owner("u1", false), owner("u2", true)]);
        assert_eq!(read(both).as_deref(), Some("u2"));
        assert_eq!(read(json!([owner("u1", false)])), None);
    }

    #[test]
    fn reads_what_an_autoscaler_scales() {
        let spec = json!({ "scaleTargetRef": { "kind": "Deployment", "name": "api" } });
        let expected = Some(("Deployment".to_string(), "api".to_string()));
        let found = read("autoscaling/v2", "HorizontalPodAutoscaler", spec.clone());
        assert_eq!(found.scale_target, expected);
        assert_eq!(read("example.com/v1", "Other", spec).scale_target, None);
        let short = json!({ "scaleTargetRef": { "name": "api" } });
        for (api_version, kind, target) in [
            ("keda.sh/v1alpha1", "ScaledObject", expected),
            ("keda.sh/v1alpha1", "ScaledJob", None),
            ("autoscaling/v2", "HorizontalPodAutoscaler", None),
        ] {
            assert_eq!(read(api_version, kind, short.clone()).scale_target, target);
        }
    }
}
