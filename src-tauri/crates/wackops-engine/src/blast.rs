//! Reads what a previewed change can affect.

use crate::WackOpsEngine;
use futures::future::join_all;
use wackops_domain::{
    ActionPreview, BlastRadius, ErrorDetail, Generation, MutationKind, MutationRequest,
    NamespaceScope, RequestState,
};
use wackops_graph::{Change, blast_radius};

/// Plural, API version and shown name of what is read.
const KINDS: [(&str, &str, &str); 13] = [
    ("pods", "v1", "Pods"),
    ("services", "v1", "Services"),
    ("ingresses", "networking.k8s.io/v1", "Ingresses"),
    ("httproutes", "gateway.networking.k8s.io/v1", "HTTPRoutes"),
    ("grpcroutes", "gateway.networking.k8s.io/v1", "GRPCRoutes"),
    (
        "horizontalpodautoscalers",
        "autoscaling/v2",
        "HorizontalPodAutoscalers",
    ),
    ("deployments", "apps/v1", "Deployments"),
    ("replicasets", "apps/v1", "ReplicaSets"),
    ("statefulsets", "apps/v1", "StatefulSets"),
    ("daemonsets", "apps/v1", "DaemonSets"),
    ("jobs", "batch/v1", "Jobs"),
    ("cronjobs", "batch/v1", "CronJobs"),
    ("persistentvolumeclaims", "v1", "PersistentVolumeClaims"),
];

/// What the change does to the object, or `None` if it cannot affect anything else.
pub(crate) fn change_of(req: &MutationRequest, preview: &ActionPreview) -> Option<Change> {
    if preview.is_noop {
        return None;
    }
    match req.mutation_kind {
        MutationKind::Delete => Some(Change::Delete),
        MutationKind::Restart => Some(Change::ReplacePods),
        MutationKind::Scale => Some(Change::ScaleTo(req.desired_replicas.unwrap_or(1).max(0))),
        MutationKind::PatchConfigMap => Some(Change::Edit),
        MutationKind::ApplyYaml => {
            let kind = req.target.kind.as_str();
            let rolls_out = matches!(kind, "Deployment" | "StatefulSet" | "DaemonSet")
                && req.target.api_version.starts_with("apps/");
            let in_template =
                |path: &str| path == "spec.template" || path.starts_with("spec.template.");
            if rolls_out && preview.diff_lines.iter().any(|d| in_template(&d.path)) {
                return Some(Change::ReplacePods);
            }
            let replicas = preview
                .diff_lines
                .iter()
                .find(|d| d.path == "spec.replicas");
            let replicas = replicas.and_then(|d| d.new_value.as_ref()?.parse().ok());
            Some(replicas.map_or(Change::Edit, Change::ScaleTo))
        }
        MutationKind::CreateYaml
        | MutationKind::RolloutUndo
        | MutationKind::SuspendCronJob
        | MutationKind::ResumeCronJob => None,
    }
}

impl WackOpsEngine {
    /// What else the change of this preview affects. `None` if it only changes the object itself.
    pub async fn get_blast_radius(
        &self,
        preview_id: &str,
    ) -> Result<Option<BlastRadius>, ErrorDetail> {
        let (context_id, target, change) = {
            let previews = self.pending_previews.read().await;
            let Some(entry) = previews.get(preview_id) else {
                return Err(ErrorDetail::new(
                    "PREVIEW_EXPIRED",
                    "This preview is too old. Refresh it.",
                    None,
                    true,
                    None,
                ));
            };
            let Some(change) = entry.change else {
                return Ok(None);
            };
            (entry.context_id.clone(), entry.target.clone(), change)
        };
        let scope = match (target.kind.as_str(), &target.namespace) {
            ("Namespace", _) => NamespaceScope::Single {
                namespace: target.name.clone(),
            },
            (_, Some(namespace)) => NamespaceScope::Single {
                namespace: namespace.clone(),
            },
            (_, None) => NamespaceScope::AllNamespaces,
        };
        // Only marks the answers, which are not handed on
        let generation = Generation(0);
        let reads = KINDS.iter().map(|(plural, api_version, name)| {
            let (context_id, scope) = (&context_id, &scope);
            async move {
                let list =
                    self.list_resources(context_id, generation, plural, Some(api_version), scope);
                (*name, *api_version, list.await)
            }
        });
        let mut all = Vec::new();
        let mut unread = Vec::new();
        for (name, api_version, list) in join_all(reads).await {
            let not_installed = api_version.starts_with("gateway.networking.k8s.io/")
                && list.state == RequestState::NotFound;
            if list.state != RequestState::Live && !not_installed {
                unread.push(name.to_string());
            }
            all.extend(list.data.unwrap_or_default());
        }
        let mut result = blast_radius(&target, change, &all);
        result.unread = unread;
        Ok(Some(result))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wackops_domain::{ContextId, DiffLineKind, RbacVerdict, ResourceRef, SemanticDiffLine};

    fn change(kind: &str, paths: &[(&str, Option<&str>)]) -> Option<Change> {
        let context_id = ContextId::new("c");
        let target = ResourceRef {
            context_id: context_id.clone(),
            api_version: "apps/v1".into(),
            kind: kind.into(),
            plural: String::new(),
            namespace: None,
            name: "api".into(),
            uid: String::new(),
            resource_version: None,
        };
        let req = MutationRequest {
            context_id: context_id.clone(),
            target: target.clone(),
            mutation_kind: MutationKind::ApplyYaml,
            desired_replicas: None,
            yaml_content: None,
            config_map_data: None,
            target_revision: None,
            preview_id: None,
            ai_attribution: None,
        };
        let line = |(path, new): &(&str, Option<&str>)| SemanticDiffLine {
            kind: DiffLineKind::Modified,
            path: path.to_string(),
            old_value: None,
            new_value: new.map(String::from),
            display: String::new(),
        };
        let preview = ActionPreview {
            preview_id: String::new(),
            context_id,
            target,
            mutation_kind: MutationKind::ApplyYaml,
            summary: String::new(),
            impact_lines: Vec::new(),
            diff_lines: paths.iter().map(line).collect(),
            security_warnings: Vec::new(),
            dry_run_passed: true,
            dry_run_message: String::new(),
            rbac_verdict: RbacVerdict::Allowed,
            write_mode_active: false,
            is_noop: paths.is_empty(),
            requires_typed_confirmation: false,
            can_execute: false,
            blocked_reason: None,
            gitops_owner: None,
            git_patch: None,
        };
        change_of(&req, &preview)
    }

    #[test]
    fn edited_yaml_replaces_pods_only_if_it_changes_their_template() {
        let image = ("spec.template.spec.containers[0].image", Some("api:2"));
        let replicas = ("spec.replicas", Some("0"));
        assert_eq!(
            change("Deployment", &[replicas, image]),
            Some(Change::ReplacePods)
        );
        assert_eq!(change("Deployment", &[replicas]), Some(Change::ScaleTo(0)));
        // Left out of the YAML, so nobody knows the new number
        assert_eq!(
            change("Deployment", &[("spec.replicas", None)]),
            Some(Change::Edit)
        );
        assert_eq!(
            change("Deployment", &[("metadata.labels.a", Some("b"))]),
            Some(Change::Edit)
        );
        assert_eq!(change("ReplicaSet", &[image]), Some(Change::Edit));
        assert_eq!(change("Deployment", &[]), None);
    }
}
