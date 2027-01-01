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

        let (tool, app, app_namespace, uses_helm) =
            if argo_app.is_some() || ARGO_OPTIONS.iter().any(|key| annotation(key).is_some()) {
                ("Argo CD", argo_app.map(String::from), None, chart)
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
/// copy the tracking ID of Argo CD to the objects that they create.
pub fn created_from(object: &ResourceSummary) -> Option<String> {
    let own = &object.resource_ref;
    let named = |kind: &str, namespace: &str, name: &str| match namespace {
        "" => format!("{kind} {name}"),
        namespace => format!("{kind} {namespace}/{name}"),
    };
    // `<application>:<group>/<kind>:<namespace>/<name>`
    let tracked = object.annotations.get(TRACKING_ID).and_then(|id| {
        let mut parts = id.splitn(3, ':').skip(1);
        let (_, kind) = parts.next()?.split_once('/')?;
        let (namespace, name) = parts.next()?.split_once('/')?;
        Some((kind, namespace, name))
    });
    if let Some((kind, namespace, name)) = tracked {
        if kind == own.kind && name == own.name {
            return None;
        }
        return Some(named(kind, namespace, name));
    }
    let owner = object.owner_refs.first()?;
    let namespace = own.namespace.as_deref().unwrap_or_default();
    Some(named(&owner.kind, namespace, &owner.name))
}
