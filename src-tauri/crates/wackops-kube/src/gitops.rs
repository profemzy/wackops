//! Turns a change of a live object into a patch for Git.

use crate::KubeError;
use crate::client::{
    parse_single_yaml_document, split_api_version, validate_manifest_target_identity,
};
use chrono::Utc;
use serde_json::{Map, Value, json};
use wackops_diagnostics::redact_json_value;
use wackops_domain::{GitOpsOwner, GitPatch, MutationKind, MutationRequest, created_from};
use wackops_domain::{ResourceRef, ResourceSummary};

/// Set by Kubernetes, kubectl or the GitOps tool, so they do not belong in Git.
const RUNTIME_FIELDS: [&str; 8] = [
    "uid",
    "resourceVersion",
    "generation",
    "creationTimestamp",
    "deletionTimestamp",
    "deletionGracePeriodSeconds",
    "managedFields",
    "selfLink",
];
const RUNTIME_ANNOTATIONS: [&str; 3] = [
    "kubectl.kubernetes.io/last-applied-configuration",
    "deployment.kubernetes.io/revision",
    "argocd.argoproj.io/tracking-id",
];

/// The patch that makes the change of `req` in Git. `live` is the object in the cluster, and
/// `title` says what the change does.
pub fn build_git_patch(
    live: &Value,
    object: &ResourceSummary,
    req: &MutationRequest,
    title: &str,
) -> Result<GitPatch, KubeError> {
    let target = &req.target;
    if target.kind == "Secret" {
        return Err(KubeError::InvalidInput(
            "WackOps does not export Secrets, because their values must not be in Git.".into(),
        ));
    }
    if let Some(source) = created_from(object) {
        return Err(KubeError::InvalidInput(format!(
            "This {} is created from {source}, so a patch for it would change nothing in Git. Change {source} instead.",
            target.kind
        )));
    }
    let live = without_runtime_fields(live);
    let desired = without_runtime_fields(&desired_object(&live, req)?);

    let mut ops = Vec::new();
    let mut replaced_lists = Vec::new();
    diff("", &live, &desired, &mut ops, &mut replaced_lists);
    if ops.is_empty() {
        return Err(KubeError::InvalidInput(
            "This change has nothing for Git, because the object already is like this.".into(),
        ));
    }

    let owner = GitOpsOwner::of(object);
    let (live, desired) = (Redacted::new(&live), Redacted::new(&desired));
    let mut notes = Vec::new();
    if ops.iter().any(|op| desired.hides(op.path())) {
        notes.push("It contains a value that looks like a password or token. Do not commit it. Keep it in a Secret instead.".into());
    }
    if owner.as_ref().is_some_and(|o| o.uses_helm) {
        notes.push("This object comes from a Helm chart. Git most likely contains the values of the chart and not these fields, so look for the value that sets them.".into());
    }
    for list in &replaced_lists {
        notes.push(format!("It replaces the whole list {list} with the one of the cluster. Compare it with Git, because the cluster can add entries of its own."));
    }
    if ops.iter().any(|op| matches!(op, Op::Test(..))) {
        notes.push("It finds list entries by their position and checks their names first. If the order in Git is different, it fails and changes nothing.".into());
    }

    let ops_json = Value::Array(ops.iter().map(Op::to_json).collect());
    let patch = to_yaml(&ops_json)?;
    Ok(GitPatch {
        kustomize: to_yaml(&json!({
            "patches": [{ "target": kustomize_target(target), "patch": patch }]
        }))?,
        json_patch: serde_json::to_string_pretty(&ops_json)
            .map_err(|e| KubeError::Internal(e.to_string()))?,
        description: describe(title, target, owner.as_ref(), &ops, &live, &desired),
        notes,
    })
}

fn to_yaml(value: &Value) -> Result<String, KubeError> {
    serde_yaml_ng::to_string(value).map_err(|e| KubeError::Internal(e.to_string()))
}

fn kustomize_target(target: &ResourceRef) -> Value {
    let (group, version) = split_api_version(&target.api_version);
    let mut fields = Map::new();
    let namespace = target.namespace.clone().unwrap_or_default();
    for (key, value) in [
        ("group", group),
        ("version", version),
        ("kind", target.kind.clone()),
        ("name", target.name.clone()),
        ("namespace", namespace),
    ] {
        if !value.is_empty() {
            fields.insert(key.into(), value.into());
        }
    }
    Value::Object(fields)
}

fn without_runtime_fields(object: &Value) -> Value {
    let mut object = object.clone();
    if let Some(root) = object.as_object_mut() {
        root.remove("status");
    }
    if let Some(metadata) = object["metadata"].as_object_mut() {
        for field in RUNTIME_FIELDS {
            metadata.remove(field);
        }
        if let Some(annotations) = metadata
            .get_mut("annotations")
            .and_then(Value::as_object_mut)
        {
            for key in RUNTIME_ANNOTATIONS {
                annotations.remove(key);
            }
        }
    }
    object
}

fn desired_object(live: &Value, req: &MutationRequest) -> Result<Value, KubeError> {
    let mut desired = live.clone();
    let change = match req.mutation_kind {
        MutationKind::Scale => {
            let replicas = req.desired_replicas.unwrap_or(1).max(0);
            json!({ "spec": { "replicas": replicas } })
        }
        MutationKind::SuspendCronJob => json!({ "spec": { "suspend": true } }),
        MutationKind::ResumeCronJob => json!({ "spec": { "suspend": false } }),
        MutationKind::Restart => {
            let now = Utc::now().to_rfc3339();
            json!({ "spec": { "template": { "metadata": { "annotations": {
                "kubectl.kubernetes.io/restartedAt": now
            } } } } })
        }
        MutationKind::PatchConfigMap => json!({ "data": req.config_map_data }),
        MutationKind::ApplyYaml => {
            let yaml = req.yaml_content.as_deref().unwrap_or_default();
            let parsed = parse_single_yaml_document(yaml)?;
            let namespaced = req.target.namespace.is_some();
            validate_manifest_target_identity(&parsed, &req.target, namespaced)?;
            return Ok(parsed);
        }
        MutationKind::CreateYaml | MutationKind::Delete | MutationKind::RolloutUndo => {
            return Err(KubeError::InvalidInput(
                "There is no patch for this action. Add or remove the file of the object in Git."
                    .into(),
            ));
        }
    };
    merge(&mut desired, &change);
    Ok(desired)
}

fn merge(into: &mut Value, change: &Value) {
    let Value::Object(change) = change else {
        *into = change.clone();
        return;
    };
    if !into.is_object() {
        *into = json!({});
    }
    for (key, value) in change {
        merge(&mut into[key.as_str()], value);
    }
}

enum Op {
    /// Also replaces a value. Unlike `replace`, it works if Git leaves the field out because the
    /// cluster fills in a default.
    Add(String, Value),
    Remove(String),
    Test(String, Value),
}

impl Op {
    fn path(&self) -> &str {
        match self {
            Self::Add(path, _) | Self::Remove(path) | Self::Test(path, _) => path,
        }
    }

    fn to_json(&self) -> Value {
        match self {
            Self::Add(path, value) => json!({ "op": "add", "path": path, "value": value }),
            Self::Remove(path) => json!({ "op": "remove", "path": path }),
            Self::Test(path, value) => json!({ "op": "test", "path": path, "value": value }),
        }
    }
}

fn diff(path: &str, old: &Value, new: &Value, ops: &mut Vec<Op>, replaced: &mut Vec<String>) {
    if old == new {
        return;
    }
    match (old, new) {
        (Value::Object(old), Value::Object(new)) => {
            for key in old.keys().filter(|key| !new.contains_key(*key)) {
                ops.push(Op::Remove(join(path, key)));
            }
            for (key, value) in new {
                match old.get(key) {
                    Some(known) => diff(&join(path, key), known, value, ops, replaced),
                    None => ops.push(Op::Add(join(path, key), value.clone())),
                }
            }
        }
        (Value::Array(old), Value::Array(new))
            if names(old).is_some_and(|known| names(new) == Some(known)) =>
        {
            for (i, (old, new)) in old.iter().zip(new).enumerate() {
                if old != new {
                    let entry = format!("{path}/{i}");
                    ops.push(Op::Test(format!("{entry}/name"), new["name"].clone()));
                    diff(&entry, old, new, ops, replaced);
                }
            }
        }
        _ => {
            if old.is_array() && new.is_array() {
                replaced.push(path.to_string());
            }
            ops.push(Op::Add(path.to_string(), new.clone()));
        }
    }
}

/// The names of list entries, if each has a different one, such as containers.
fn names(list: &[Value]) -> Option<Vec<&str>> {
    let names: Vec<&str> = list
        .iter()
        .map(|entry| entry["name"].as_str())
        .collect::<Option<_>>()?;
    let unique: std::collections::BTreeSet<_> = names.iter().collect();
    (unique.len() == names.len()).then_some(names)
}

fn join(path: &str, key: &str) -> String {
    format!("{path}/{}", key.replace('~', "~0").replace('/', "~1"))
}

/// An object next to a copy of it without sensitive values.
struct Redacted<'a> {
    original: &'a Value,
    safe: Value,
}

impl<'a> Redacted<'a> {
    fn new(original: &'a Value) -> Self {
        Self {
            original,
            safe: redact_json_value(original),
        }
    }

    fn hides(&self, path: &str) -> bool {
        self.original.pointer(path) != self.safe.pointer(path)
    }

    fn show(&self, path: &str) -> Option<String> {
        const MAX: usize = 140;
        let text = self.safe.pointer(path)?.to_string();
        Some(match text.char_indices().nth(MAX) {
            Some((end, _)) => format!("{}...", &text[..end]),
            None => text,
        })
    }
}

fn describe(
    title: &str,
    target: &ResourceRef,
    owner: Option<&GitOpsOwner>,
    ops: &[Op],
    live: &Redacted,
    desired: &Redacted,
) -> String {
    let name = match &target.namespace {
        Some(namespace) => format!("{namespace}/{}", target.name),
        None => target.name.clone(),
    };
    let mut text = format!(
        "## {title}\n\n- **Object:** {} `{name}` (`{}`)\n",
        target.kind, target.api_version
    );
    if let Some(owner) = owner {
        let app = owner.app.as_ref().map(|app| format!(", `{app}`"));
        let app = app.unwrap_or_default();
        text += &format!("- **Managed by:** {}{app}\n", owner.tool);
    }
    text += "\n### Changed fields\n\n```\n";
    for op in ops.iter().filter(|op| !matches!(op, Op::Test(..))) {
        let path = op.path();
        let value = |from: &Redacted| from.show(path).unwrap_or_else(|| "not set".into());
        text += &format!("{path}: {} -> {}\n", value(live), value(desired));
    }
    text + "```\n"
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::projection::project_dynamic_object;
    use wackops_domain::ContextId;

    fn change(kind: MutationKind) -> MutationRequest {
        MutationRequest {
            context_id: ContextId::new("c"),
            target: ResourceRef {
                context_id: ContextId::new("c"),
                api_version: "apps/v1".into(),
                kind: "Deployment".into(),
                plural: "deployments".into(),
                namespace: Some("shop".into()),
                name: "api".into(),
                uid: String::new(),
                resource_version: None,
            },
            mutation_kind: kind,
            desired_replicas: None,
            yaml_content: None,
            config_map_data: None,
            target_revision: None,
            preview_id: None,
            ai_attribution: None,
        }
    }

    fn deployment() -> Value {
        json!({
            "apiVersion": "apps/v1", "kind": "Deployment",
            "metadata": {
                "name": "api", "namespace": "shop", "uid": "u", "resourceVersion": "7", "generation": 3,
                "annotations": {
                    "argocd.argoproj.io/tracking-id": "shop-app:apps/Deployment:shop/api",
                    "example.com/a~b": "1"
                }
            },
            "spec": {
                "replicas": 2,
                "template": { "spec": { "containers": [
                    { "name": "api", "image": "api:1", "args": ["-v"], "env": [{ "name": "MODE", "value": "a" }] },
                    { "name": "proxy", "image": "proxy:1" }
                ] } }
            },
            "status": { "replicas": 2 }
        })
    }

    fn patch(live: &Value, req: &MutationRequest) -> Result<GitPatch, String> {
        let object = serde_json::from_value(live.clone()).unwrap();
        let t = &req.target;
        let summary =
            project_dynamic_object(&t.context_id, &t.api_version, &t.kind, &t.plural, &object);
        build_git_patch(live, &summary, req, "Change it").map_err(|e| e.to_string())
    }

    fn edited(edit: impl FnOnce(&mut Value)) -> MutationRequest {
        let mut yaml = deployment();
        edit(&mut yaml);
        MutationRequest {
            yaml_content: Some(serde_yaml_ng::to_string(&yaml).unwrap()),
            ..change(MutationKind::ApplyYaml)
        }
    }

    fn ops(patch: &GitPatch) -> Value {
        serde_json::from_str(&patch.json_patch).unwrap()
    }

    #[test]
    fn exports_a_scale_for_kustomize_and_as_json() {
        let req = MutationRequest {
            desired_replicas: Some(5),
            ..change(MutationKind::Scale)
        };
        let patch = patch(&deployment(), &req).unwrap();
        let expected = json!([{ "op": "add", "path": "/spec/replicas", "value": 5 }]);
        assert_eq!(ops(&patch), expected);
        let kustomize: Value = serde_yaml_ng::from_str(&patch.kustomize).unwrap();
        let entry = &kustomize["patches"][0];
        assert_eq!(
            entry["target"],
            json!({ "group": "apps", "version": "v1", "kind": "Deployment", "name": "api", "namespace": "shop" })
        );
        let inner: Value = serde_yaml_ng::from_str(entry["patch"].as_str().unwrap()).unwrap();
        assert_eq!(inner, expected);
        assert_eq!(
            patch.description,
            "## Change it\n\n- **Object:** Deployment `shop/api` (`apps/v1`)\n- **Managed by:** Argo CD, `shop-app`\n\n### Changed fields\n\n```\n/spec/replicas: 2 -> 5\n```\n"
        );
        assert_eq!(patch.notes, Vec::<String>::new());
    }

    #[test]
    fn changes_list_entries_only_after_checking_their_name() {
        let req = edited(|yaml| {
            let containers = &mut yaml["spec"]["template"]["spec"]["containers"];
            containers[1]["image"] = json!("proxy:2");
            containers[0]["args"] = json!(["-v", "-q"]);
            yaml["metadata"]["annotations"]["example.com/a~b"] = json!("2");
            yaml["metadata"]["resourceVersion"] = json!("8");
            yaml["spec"].as_object_mut().unwrap().remove("replicas");
        });
        let patch = patch(&deployment(), &req).unwrap();
        let containers = "/spec/template/spec/containers";
        assert_eq!(
            ops(&patch),
            json!([
                { "op": "add", "path": "/metadata/annotations/example.com~1a~0b", "value": "2" },
                { "op": "remove", "path": "/spec/replicas" },
                { "op": "test", "path": format!("{containers}/0/name"), "value": "api" },
                { "op": "add", "path": format!("{containers}/0/args"), "value": ["-v", "-q"] },
                { "op": "test", "path": format!("{containers}/1/name"), "value": "proxy" },
                { "op": "add", "path": format!("{containers}/1/image"), "value": "proxy:2" },
            ])
        );
        let notes = patch.notes.join("\n");
        assert!(
            notes.contains("whole list /spec/template/spec/containers/0/args"),
            "{notes}"
        );
        assert!(notes.contains("checks their names first"), "{notes}");
    }

    #[test]
    fn warns_about_a_value_that_looks_like_a_password_and_hides_it_in_the_description() {
        let req = edited(|yaml| {
            let container = &mut yaml["spec"]["template"]["spec"]["containers"][0];
            container["env"] = json!([{ "name": "DB_PASSWORD", "value": "hunter2-hunter2" }]);
        });
        let patch = patch(&deployment(), &req).unwrap();
        assert!(
            patch.notes[0].contains("password or token"),
            "{:?}",
            patch.notes
        );
        assert!(
            !patch.description.contains("hunter2"),
            "{}",
            patch.description
        );
    }

    #[test]
    fn refuses_what_a_patch_in_git_cannot_do() {
        let scale = MutationRequest {
            desired_replicas: Some(5),
            ..change(MutationKind::Scale)
        };
        // KServe copies the tracking ID of the InferenceService to its Deployment
        let mut created = deployment();
        created["metadata"]["annotations"]["argocd.argoproj.io/tracking-id"] =
            json!("ai:serving.kserve.io/InferenceService:shop/chat");
        let error = patch(&created, &scale).unwrap_err();
        assert!(error.contains("InferenceService shop/chat"), "{error}");

        let same = MutationRequest {
            desired_replicas: Some(2),
            ..scale.clone()
        };
        assert!(patch(&deployment(), &same).is_err());
        assert!(patch(&deployment(), &change(MutationKind::Delete)).is_err());

        let mut secret = scale;
        secret.target.kind = "Secret".into();
        let error = patch(&deployment(), &secret).unwrap_err();
        assert!(error.contains("Secrets"), "{error}");
    }

    #[test]
    fn says_if_git_contains_values_of_a_chart_instead() {
        let mut live = deployment();
        live["metadata"]["labels"] = json!({ "app.kubernetes.io/managed-by": "Helm" });
        let patch = patch(&live, &change(MutationKind::Restart)).unwrap();
        assert!(patch.notes[0].contains("Helm chart"), "{:?}", patch.notes);
        assert!(patch.description.contains("Argo CD, `shop-app`"));
    }

    #[test]
    fn finds_the_owner_of_an_object() {
        let owner = |labels: Value, annotations: Value, owners: Value| {
            let object = json!({
                "apiVersion": "apps/v1", "kind": "Deployment",
                "metadata": { "name": "api", "namespace": "shop", "labels": labels, "annotations": annotations, "ownerReferences": owners }
            });
            let object = serde_json::from_value(object).unwrap();
            project_dynamic_object(
                &ContextId::new("c"),
                "apps/v1",
                "Deployment",
                "deployments",
                &object,
            )
            .gitops_owner()
        };
        let none = json!({});
        let found = |tool: &str, app: &str| GitOpsOwner {
            tool: tool.into(),
            app: Some(app.into()),
            ..Default::default()
        };
        assert_eq!(owner(none.clone(), none.clone(), json!([])), None);
        assert_eq!(
            owner(
                none.clone(),
                json!({ "argocd.argoproj.io/tracking-id": "a:apps/Deployment:shop/api" }),
                json!([])
            ),
            Some(found("Argo CD", "a"))
        );
        assert_eq!(
            owner(
                json!({ "argocd.argoproj.io/secret-type": "cluster" }),
                none.clone(),
                json!([])
            ),
            None
        );
        assert_eq!(
            owner(
                json!({ "helm.toolkit.fluxcd.io/name": "r", "helm.toolkit.fluxcd.io/namespace": "flux", "app.kubernetes.io/managed-by": "Helm" }),
                json!({ "meta.helm.sh/release-name": "r" }),
                json!([])
            ),
            Some(GitOpsOwner {
                app_namespace: Some("flux".into()),
                uses_helm: true,
                ..found("Flux", "r")
            })
        );
        assert_eq!(
            owner(
                none,
                json!({ "meta.helm.sh/release-name": "r", "meta.helm.sh/release-namespace": "ns" }),
                json!([{ "apiVersion": "example.com/v1", "kind": "Shop", "name": "main", "uid": "u" }])
            ),
            Some(GitOpsOwner {
                app_namespace: Some("ns".into()),
                created_from: Some("Shop shop/main".into()),
                uses_helm: true,
                ..found("Helm", "r")
            })
        );
    }
}
