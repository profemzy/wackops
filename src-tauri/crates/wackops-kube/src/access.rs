//! Reads what roles allow and who has them.

use crate::projection::str_at;
use serde_json::Value;
use wackops_domain::{AccessFacts, AccessRule, AccessSubject};

pub fn access_facts(api_version: &str, kind: &str, data: &Value) -> Option<AccessFacts> {
    if !api_version.starts_with("rbac.authorization.k8s.io/") {
        return None;
    }
    let list = |field: &str| data[field].as_array().into_iter().flatten();
    match kind {
        "Role" | "ClusterRole" => Some(AccessFacts::Role(list("rules").map(rule).collect())),
        "RoleBinding" | "ClusterRoleBinding" => {
            let role = |field| str_at(data, &["roleRef", field]).map(String::from);
            Some(AccessFacts::Binding {
                role_kind: role("kind")?,
                role_name: role("name")?,
                subjects: list("subjects").filter_map(subject).collect(),
            })
        }
        _ => None,
    }
}

fn rule(rule: &Value) -> AccessRule {
    let texts = |field: &str| {
        let items = rule[field].as_array().into_iter().flatten();
        items.filter_map(Value::as_str).map(String::from).collect()
    };
    AccessRule {
        verbs: texts("verbs"),
        groups: texts("apiGroups"),
        resources: texts("resources"),
        names: texts("resourceNames"),
        urls: texts("nonResourceURLs"),
    }
}

fn subject(subject: &Value) -> Option<AccessSubject> {
    let text = |field: &str| subject[field].as_str().map(String::from);
    Some(AccessSubject {
        kind: text("kind")?,
        name: text("name")?,
        namespace: text("namespace"),
    })
}
