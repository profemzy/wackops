//! Turns a change of a live object into a patch for Git.

use crate::KubeError;
use crate::client::{
    parse_single_yaml_document, split_api_version, validate_manifest_target_identity,
};
use serde_json::{Value, json};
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

/// The patch that makes the change of `req` in Git. `live` is the object that the preview read,
/// `after` is what a partial YAML makes of it, `title` says what the change does, and `now` is the
/// time of a restart.
pub fn build_git_patch(
    live: &Value,
    after: Option<&Value>,
    object: &ResourceSummary,
    req: &MutationRequest,
    title: &str,
    now: &str,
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
    let desired = desired_object(live, after, req, now)?;
    let version = |object: &Value| {
        object["metadata"]["resourceVersion"]
            .as_str()
            .map(String::from)
    };
    let outdated = version(&desired).is_some_and(|known| Some(known) != version(live));
    let live = without_runtime_fields(live);
    let desired = without_runtime_fields(&desired);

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
    if outdated {
        notes.push("The object changed after this YAML was loaded, so the patch can undo newer changes. Refresh the object and edit it again.".into());
    }
    if ops.iter().any(|op| desired.hides(op.path())) {
        notes.push("It contains a value that looks like a password or token. Do not commit it. Keep it in a Secret instead.".into());
    }
    if owner.as_ref().is_some_and(|o| o.uses_helm) {
        notes.push("This object comes from a Helm chart. Git most likely contains the values of the chart and not these fields, so look for the value that sets them.".into());
    }
    let edited = req.mutation_kind == MutationKind::ApplyYaml;
    if edited && ops.iter().any(|op| matches!(op, Op::Remove(_))) {
        notes.push("It removes the fields that the YAML leaves out. Do not use it if the YAML is only a part of the object.".into());
    }
    for list in &replaced_lists {
        notes.push(format!("It replaces the whole list {list} with the one of the cluster. Compare it with Git, because the cluster can add entries of its own."));
    }
    if ops.iter().any(|op| matches!(op, Op::Test(..))) {
        notes.push("It finds list entries by their position and checks their names first. If the order in Git is different, it fails and changes nothing.".into());
    }

    notes.push(format!(
        "Kustomize changes every {} with this name, and skips the patch without an error if it finds none.",
        target.kind
    ));

    let ops_json = Value::Array(ops.iter().map(Op::to_json).collect());
    let json_patch = to_json_text(&ops_json)?;
    Ok(GitPatch {
        kustomize: kustomize_entry(target, &json_patch)?,
        description: describe(title, target, owner.as_ref(), &ops, &live, &desired),
        json_patch,
        notes,
    })
}

/// Warns that the dry-run failed. The reason is left out, because it can contain values.
pub fn with_rejection(mut patch: GitPatch) -> GitPatch {
    patch.notes.insert(
        0,
        "The cluster rejected this change in the dry-run, so it can fail from Git too.".into(),
    );
    patch.description +=
        "\n**Warning:** the cluster rejected this change in a dry-run. Check it before merging.\n";
    patch
}

/// JSON that stays the same as part of YAML, which takes some more characters for line breaks.
fn to_json_text(value: &Value) -> Result<String, KubeError> {
    let text =
        serde_json::to_string_pretty(value).map_err(|e| KubeError::Internal(e.to_string()))?;
    let escape = |c: char| match c {
        '\u{7f}'..='\u{9f}' | '\u{2028}' | '\u{2029}' | '\u{feff}' => {
            format!("\\u{:04x}", c as u32)
        }
        c => c.to_string(),
    };
    Ok(text.chars().map(escape).collect())
}

/// Contains JSON, because Kustomize reads a plain `yes` or `1_000` in YAML as another type.
/// It has no namespace, because files in Git often leave it to Kustomize or Argo CD.
fn kustomize_entry(target: &ResourceRef, json_patch: &str) -> Result<String, KubeError> {
    let (group, version) = split_api_version(&target.api_version);
    let mut text = String::from("patches:\n  - target:\n");
    for (key, value) in [
        ("group", group),
        ("version", version),
        ("kind", target.kind.clone()),
        ("name", escape_regex(&target.name)),
    ] {
        if !value.is_empty() {
            text += &format!("      {key}: {}\n", to_json_text(&value.into())?);
        }
    }
    text += "    patch: |-\n";
    for line in json_patch.lines() {
        text += &format!("      {line}\n");
    }
    Ok(text)
}

/// Kustomize takes the name of a target as a regular expression.
fn escape_regex(name: &str) -> String {
    let mut text = String::new();
    for c in name.chars() {
        if !c.is_alphanumeric() && !"-_:/".contains(c) {
            text.push('\\');
        }
        text.push(c);
    }
    text
}

/// The object without what only Kubernetes sets.
pub fn without_server_fields(object: &Value) -> Value {
    let mut object = object.clone();
    if let Some(root) = object.as_object_mut() {
        root.remove("status");
    }
    if let Some(metadata) = object["metadata"].as_object_mut() {
        for field in RUNTIME_FIELDS {
            metadata.remove(field);
        }
    }
    object
}

fn without_runtime_fields(object: &Value) -> Value {
    let mut object = without_server_fields(object);
    if let Some(metadata) = object["metadata"].as_object_mut()
        && let Some(annotations) = metadata
            .get_mut("annotations")
            .and_then(Value::as_object_mut)
    {
        for key in RUNTIME_ANNOTATIONS {
            annotations.remove(key);
        }
        if annotations.is_empty() {
            metadata.remove("annotations");
        }
    }
    object
}

fn desired_object(
    live: &Value,
    after: Option<&Value>,
    req: &MutationRequest,
    now: &str,
) -> Result<Value, KubeError> {
    let mut desired = live.clone();
    let change = match req.mutation_kind {
        MutationKind::Scale => {
            let replicas = req.desired_replicas.unwrap_or(1).max(0);
            json!({ "spec": { "replicas": replicas } })
        }
        MutationKind::SuspendCronJob => json!({ "spec": { "suspend": true } }),
        MutationKind::ResumeCronJob => json!({ "spec": { "suspend": false } }),
        MutationKind::Restart => {
            json!({ "spec": { "template": { "metadata": { "annotations": {
                "kubectl.kubernetes.io/restartedAt": now
            } } } } })
        }
        // Also removes the keys that the request leaves out
        MutationKind::PatchConfigMap => {
            desired["data"] = json!(req.config_map_data.clone().unwrap_or_default());
            return Ok(desired);
        }
        MutationKind::PatchYaml => {
            return after.map(without_server_fields).ok_or_else(|| {
                KubeError::InvalidInput("It is not known what this change does.".into())
            });
        }
        MutationKind::ApplyYaml => {
            let yaml = req.yaml_content.as_deref().unwrap_or_default();
            let mut parsed = parse_single_yaml_document(yaml)?;
            let namespaced = req.target.namespace.is_some();
            validate_manifest_target_identity(&parsed, &req.target, namespaced)?;
            if namespaced {
                parsed["metadata"]["namespace"] = json!(req.target.namespace);
            }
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

/// Fields that name a Secret. They contain no secret.
const REFERENCES: [&str; 4] = [
    "secretKeyRef",
    "secretRef",
    "secretName",
    "imagePullSecrets",
];

fn restore_references(original: &Value, safe: &mut Value) {
    match (original, safe) {
        (Value::Object(original), Value::Object(safe)) => {
            for (key, value) in original {
                if REFERENCES.contains(&key.as_str()) {
                    safe.insert(key.clone(), value.clone());
                } else if let Some(safe) = safe.get_mut(key) {
                    restore_references(value, safe);
                }
            }
        }
        (Value::Array(original), Value::Array(safe)) => {
            for (value, safe) in original.iter().zip(safe) {
                restore_references(value, safe);
            }
        }
        _ => {}
    }
}

/// An object next to a copy of it without sensitive values.
struct Redacted<'a> {
    original: &'a Value,
    safe: Value,
}

impl<'a> Redacted<'a> {
    fn new(original: &'a Value) -> Self {
        let mut safe = redact_json_value(original);
        restore_references(original, &mut safe);
        Self { original, safe }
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
        build_git_patch(
            live,
            None,
            &summary,
            req,
            "Change it",
            "2027-01-01T00:00:00Z",
        )
        .map_err(|e| e.to_string())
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
        assert_eq!(
            patch.kustomize,
            r#"patches:
  - target:
      group: "apps"
      version: "v1"
      kind: "Deployment"
      name: "api"
    patch: |-
      [
        {
          "op": "add",
          "path": "/spec/replicas",
          "value": 5
        }
      ]
"#
        );
        assert_eq!(
            patch.description,
            "## Change it\n\n- **Object:** Deployment `shop/api` (`apps/v1`)\n- **Managed by:** Argo CD, `shop-app`\n\n### Changed fields\n\n```\n/spec/replicas: 2 -> 5\n```\n"
        );
        assert_eq!(patch.notes.len(), 1, "{:?}", patch.notes);
    }

    #[test]
    fn changes_list_entries_only_after_checking_their_name() {
        let req = edited(|yaml| {
            let containers = &mut yaml["spec"]["template"]["spec"]["containers"];
            containers[1]["image"] = json!("proxy:2");
            containers[0]["args"] = json!(["-v", "-q"]);
            yaml["metadata"]["annotations"]["example.com/a~b"] = json!("2");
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
        assert!(notes.contains("fields that the YAML leaves out"), "{notes}");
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
    fn keeps_strings_that_yaml_takes_for_something_else() {
        let live = json!({ "apiVersion": "v1", "kind": "ConfigMap", "metadata": { "name": "a.b", "namespace": "shop" } });
        let values = ["yes", "1_000", "\tx\ny", "a\u{2028}b"];
        let data = values.iter().enumerate();
        let mut req = MutationRequest {
            config_map_data: Some(
                data.map(|(i, v)| (format!("k{i}"), v.to_string()))
                    .collect(),
            ),
            ..change(MutationKind::PatchConfigMap)
        };
        req.target.api_version = "v1".into();
        req.target.kind = "ConfigMap".into();
        req.target.name = "a.b".into();
        let patch = patch(&live, &req).unwrap();
        assert!(
            patch.kustomize.contains(r#"name: "a\\.b""#),
            "{}",
            patch.kustomize
        );
        let entry: Value = serde_yaml_ng::from_str(&patch.kustomize).unwrap();
        let inner = entry["patches"][0]["patch"].as_str().unwrap();
        assert_eq!(serde_json::from_str::<Value>(inner).unwrap(), ops(&patch));
        for (i, value) in values.iter().enumerate() {
            assert_eq!(ops(&patch)[0]["value"][format!("k{i}")], json!(value));
        }
        assert!(!inner.contains('\u{2028}'));
    }

    #[test]
    fn removes_the_keys_that_a_config_map_loses() {
        let live = json!({
            "apiVersion": "v1", "kind": "ConfigMap",
            "metadata": { "name": "api", "namespace": "shop" }, "data": { "a": "1", "b": "2" }
        });
        let mut req = MutationRequest {
            config_map_data: Some([("a".to_string(), "1".to_string())].into()),
            ..change(MutationKind::PatchConfigMap)
        };
        req.target.kind = "ConfigMap".into();
        assert_eq!(
            ops(&patch(&live, &req).unwrap()),
            json!([{ "op": "remove", "path": "/data/b" }])
        );
    }

    #[test]
    fn says_if_the_yaml_is_older_than_the_object() {
        let mut live = deployment();
        live["metadata"]["resourceVersion"] = json!("8");
        live["spec"]["replicas"] = json!(5);
        let req = edited(|yaml| {
            yaml["metadata"]
                .as_object_mut()
                .unwrap()
                .remove("namespace");
        });
        let patch = patch(&live, &req).unwrap();
        assert_eq!(
            ops(&patch),
            json!([{ "op": "add", "path": "/spec/replicas", "value": 2 }])
        );
        assert!(
            patch.notes[0].contains("undo newer changes"),
            "{:?}",
            patch.notes
        );
    }

    #[test]
    fn does_not_take_the_name_of_a_secret_for_a_secret() {
        let reference = json!({ "secretKeyRef": { "name": "db-password", "key": "password" } });
        let req = edited(|yaml| {
            yaml["spec"]["template"]["spec"]["containers"][0]["env"] =
                json!([{ "name": "DB_PASSWORD", "valueFrom": reference }]);
        });
        let patch = patch(&deployment(), &req).unwrap();
        let notes = patch.notes.join("\n");
        assert!(!notes.contains("password"), "{notes}");
        assert!(
            patch.description.contains("db-password"),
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

        // Knative copies the one of its Service to a Service of Kubernetes with the same name, and
        // tools can copy an object to another namespace
        for (id, source) in [
            (
                "ai:example.com/Deployment:shop/api",
                "Deployment (example.com) shop/api",
            ),
            ("ai:apps/Deployment:other/api", "Deployment other/api"),
        ] {
            created["metadata"]["annotations"]["argocd.argoproj.io/tracking-id"] = json!(id);
            let error = patch(&created, &scale).unwrap_err();
            assert!(
                error.contains(&format!("created from {source},")),
                "{error}"
            );
        }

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
                none.clone(),
                json!({ "argocd.argoproj.io/tracking-id": "team_a:apps/Deployment:shop/api" }),
                json!([])
            ),
            Some(GitOpsOwner {
                app_namespace: Some("team".into()),
                ..found("Argo CD", "a")
            })
        );
        assert_eq!(
            owner(
                json!({ "kustomize.toolkit.fluxcd.io/name": "k" }),
                json!({ "argocd.argoproj.io/sync-wave": "1" }),
                json!([])
            ),
            Some(found("Flux", "k"))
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
