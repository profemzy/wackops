use crate::ResourceSummary;
use serde::{Deserialize, Serialize};

/// The tool that keeps an object as it is in Git or in a Helm release, and can undo live changes.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitOpsOwner {
    pub tool: String,
    /// The Argo CD application, Flux object, Helm release or Fleet bundle.
    pub app: Option<String>,
    pub app_namespace: Option<String>,
    /// The object that this one is created from, such as `InferenceService ai/chat`. Git contains
    /// that one and not this one.
    pub created_from: Option<String>,
    /// Git most likely contains values of a chart instead of the fields of this object.
    pub uses_helm: bool,
}

/// A change as text for Git. WackOps does not write to Git.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitPatch {
    /// An entry for `kustomization.yaml`.
    pub kustomize: String,
    /// The same operations as RFC 6902 JSON.
    pub json_patch: String,
    /// Markdown for a pull request or merge request.
    pub description: String,
    /// What to check before using it.
    pub notes: Vec<String>,
}

const TRACKING_ID: &str = "argocd.argoproj.io/tracking-id";

/// Argo CD annotations that people put on objects in Git. Others, such as the type of a cluster
/// Secret, do not mean that Argo CD manages the object.
const ARGO_OPTIONS: [&str; 4] = [
    "argocd.argoproj.io/sync-wave",
    "argocd.argoproj.io/sync-options",
    "argocd.argoproj.io/compare-options",
    "argocd.argoproj.io/hook",
];

impl GitOpsOwner {
    pub fn of(object: &ResourceSummary) -> Option<Self> {
        let annotation = |key: &str| object.annotations.get(key).filter(|v| !v.is_empty());
        let label = |key: &str| object.labels.get(key).filter(|v| !v.is_empty());
        let helm_label =
            label("app.kubernetes.io/managed-by").is_some_and(|v| v.eq_ignore_ascii_case("helm"));
        let release = annotation("meta.helm.sh/release-name");
        let chart = helm_label || release.is_some() || label("helm.sh/chart").is_some();

        let tracking = annotation(TRACKING_ID);
        let argo_app = tracking
            .and_then(|id| id.split(':').next())
            .or(annotation("argocd.argoproj.io/instance").map(String::as_str))
            .or(label("argocd.argoproj.io/instance").map(String::as_str));
        let flux = |kind: &str| {
            let key = |field: &str| format!("{kind}.toolkit.fluxcd.io/{field}");
            label(&key("name")).map(|name| (name, label(&key("namespace"))))
        };

        let (tool, app, app_namespace, uses_helm) = if let Some(app) = argo_app {
            // `<namespace>_<name>` if the application is not in the namespace of Argo CD
            let (namespace, name) = match app.split_once('_') {
                Some((namespace, name)) => (Some(namespace.to_string()), name),
                None => (None, app),
            };
            ("Argo CD", Some(name.to_string()), namespace, chart)
        } else if let Some((name, namespace)) = flux("kustomize") {
            ("Flux", Some(name.clone()), namespace.cloned(), false)
        } else if let Some((name, namespace)) = flux("helm") {
            ("Flux", Some(name.clone()), namespace.cloned(), true)
        } else if let Some(id) = annotation("objectset.rio.cattle.io/id") {
            let bundle = label("fleet.cattle.io/bundle-name").unwrap_or(id);
            ("Fleet / Rancher", Some(bundle.clone()), None, chart)
        } else if helm_label || release.is_some() {
            let namespace = annotation("meta.helm.sh/release-namespace");
            ("Helm", release.cloned(), namespace.cloned(), true)
        } else if ARGO_OPTIONS.iter().any(|key| annotation(key).is_some()) {
            ("Argo CD", None, None, chart)
        } else {
            return None;
        };
        Some(Self {
            tool: tool.into(),
            app,
            app_namespace,
            created_from: created_from(object),
            uses_helm,
        })
    }
}

/// The object that `object` is created from, if it is not in Git itself. Controllers such as KServe
/// and Knative copy the tracking ID of Argo CD to the objects that they create.
pub fn created_from(object: &ResourceSummary) -> Option<String> {
    let own = &object.resource_ref;
    let own_group = own
        .api_version
        .split_once('/')
        .map_or("", |(group, _)| group);
    let own_namespace = own.namespace.as_deref().unwrap_or_default();
    let named = |kind: &str, namespace: &str, name: &str| match namespace {
        "" => format!("{kind} {name}"),
        namespace => format!("{kind} {namespace}/{name}"),
    };
    // `<application>:<group>/<kind>:<namespace>/<name>`
    let tracked = object.annotations.get(TRACKING_ID).and_then(|id| {
        let mut parts = id.splitn(3, ':').skip(1);
        let (group, kind) = parts.next()?.split_once('/')?;
        let (namespace, name) = parts.next()?.split_once('/')?;
        Some((group, kind, namespace, name))
    });
    if let Some((group, kind, namespace, name)) = tracked {
        let same_kind = group == own_group && kind == own.kind;
        // For an object without a namespace, the ID can name the one that Argo CD deploys to
        let same_namespace = own_namespace.is_empty() || namespace == own_namespace;
        if same_kind && same_namespace && name == own.name {
            return None;
        }
        // Knative has a Service too
        let kind = match kind == own.kind && !same_kind {
            true => format!("{kind} ({group})"),
            false => kind.to_string(),
        };
        return Some(named(&kind, namespace, name));
    }
    let owner = object.owner_refs.first()?;
    Some(named(&owner.kind, own_namespace, &owner.name))
}
