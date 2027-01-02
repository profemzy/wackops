//! Reads what a previewed change can affect.

use crate::{WackOpsEngine, unreadable_error};
use futures::future::join_all;
use wackops_domain::{
    ActionPreview, ApiResourceDescriptor, BlastRadius, ContextId, DiffLineKind, ErrorDetail,
    Generation, MutationKind, MutationRequest, NamespaceScope, RequestState, ResourceRef,
    ResourceSummary, SimulatedChange,
};
use wackops_graph::{
    Change, Template, blast_radius, gpu_need, gpu_warning, uses_devices, waits_for_devices,
};
use wackops_kube::client::list_dynamic_resources;

/// API group, plural and shown name of what is read.
const KINDS: [(&str, &str, &str); 14] = [
    ("", "pods", "Pods"),
    ("", "services", "Services"),
    ("", "persistentvolumeclaims", "PersistentVolumeClaims"),
    ("networking.k8s.io", "ingresses", "Ingresses"),
    ("gateway.networking.k8s.io", "httproutes", "HTTPRoutes"),
    ("gateway.networking.k8s.io", "grpcroutes", "GRPCRoutes"),
    (
        "autoscaling",
        "horizontalpodautoscalers",
        "HorizontalPodAutoscalers",
    ),
    ("keda.sh", "scaledobjects", "ScaledObjects"),
    ("apps", "deployments", "Deployments"),
    ("apps", "replicasets", "ReplicaSets"),
    ("apps", "statefulsets", "StatefulSets"),
    ("apps", "daemonsets", "DaemonSets"),
    ("batch", "jobs", "Jobs"),
    ("batch", "cronjobs", "CronJobs"),
];

/// Whether the object counts Pods, and whether it replaces them for a new template.
fn pods_of(target: &ResourceRef) -> (bool, bool) {
    // Other kinds can count something else than Pods, or replace them in another way
    let kind = match target.api_version.starts_with("apps/") {
        true => target.kind.as_str(),
        false => "",
    };
    (
        matches!(kind, "Deployment" | "StatefulSet" | "ReplicaSet"),
        matches!(kind, "Deployment" | "StatefulSet" | "DaemonSet"),
    )
}

/// What the change does to the object, or `None` if it cannot affect anything else.
pub(crate) fn change_of(req: &MutationRequest, preview: &ActionPreview) -> Option<Change> {
    if preview.is_noop {
        return None;
    }
    let pods = |scale_to, template| Some(Change::Pods { scale_to, template });
    let (has_replicas, rolls_out) = pods_of(&req.target);
    match preview.mutation_kind {
        MutationKind::Delete => Some(Change::Delete),
        MutationKind::Restart if rolls_out => pods(None, Template::Changed),
        MutationKind::Scale if has_replicas => {
            pods(Some(req.desired_replicas.unwrap_or(1)), Template::Same)
        }
        MutationKind::Restart | MutationKind::Scale | MutationKind::PatchConfigMap => {
            Some(Change::Edit)
        }
        MutationKind::ApplyYaml | MutationKind::PatchYaml if !has_replicas && !rolls_out => {
            Some(Change::Edit)
        }
        MutationKind::ApplyYaml | MutationKind::PatchYaml => {
            let lines = &preview.diff_lines;
            let under = |field: &str| {
                let field = field.to_string();
                move |path: &str| path == field || path.starts_with(&format!("{field}."))
            };
            let (template, strategy, update_strategy) = (
                under("spec.template"),
                under("spec.strategy"),
                under("spec.updateStrategy"),
            );
            let mut in_template = lines.iter().filter(|d| template(&d.path)).peekable();
            let strategy_changes = lines
                .iter()
                .any(|d| strategy(&d.path) || update_strategy(&d.path) || d.path == "spec.paused");
            let template = if !rolls_out || in_template.peek().is_none() {
                Template::Same
            } else if strategy_changes || in_template.all(|d| d.kind == DiffLineKind::Removed) {
                // The cluster keeps many fields that the YAML only leaves out
                Template::MayChange
            } else {
                Template::Changed
            };
            let replicas = lines
                .iter()
                .find(|d| has_replicas && d.path == "spec.replicas");
            let replicas = replicas.and_then(|d| d.new_value.as_ref()?.parse().ok());
            if replicas.is_none() && template == Template::Same {
                return Some(Change::Edit);
            }
            pods(replicas, template)
        }
        MutationKind::CreateYaml
        | MutationKind::RolloutUndo
        | MutationKind::SuspendCronJob
        | MutationKind::ResumeCronJob => None,
    }
}

/// The new Pods ask for the same GPUs as the old ones, as far as the change tells.
pub(crate) fn keeps_gpus(preview: &ActionPreview) -> bool {
    let can_change_gpus = |path: &str| {
        // A whole container can come or go with its GPUs
        let whole = match path.strip_prefix("spec.template.spec.") {
            Some(field) => {
                !field.contains('.')
                    && (field.starts_with("containers") || field.starts_with("initContainers"))
            }
            None => matches!(path, "spec" | "spec.template" | "spec.template.spec"),
        };
        whole || path.contains(".resources")
    };
    !preview.diff_lines.iter().any(|d| can_change_gpus(&d.path))
}

impl WackOpsEngine {
    /// What else the change of this preview affects. `None` if it only changes the object itself.
    pub async fn get_blast_radius(
        &self,
        preview_id: &str,
    ) -> Result<Option<BlastRadius>, ErrorDetail> {
        let (target, change, keeps_gpus) = {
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
            (entry.target.clone(), change, entry.keeps_gpus)
        };
        let radius = self.radius_of(&target, change, keeps_gpus).await;
        Ok(Some(radius))
    }

    /// What a change would affect. Only reads. `None` if the object is already like this.
    pub async fn simulate_change(
        &self,
        target: &ResourceRef,
        change: SimulatedChange,
    ) -> Result<Option<BlastRadius>, ErrorDetail> {
        let (has_replicas, rolls_out) = pods_of(target);
        let scales_to_zero = change == SimulatedChange::ScaleToZero;
        let pods = |scale_to, template| Some(Change::Pods { scale_to, template });
        let change = match change {
            SimulatedChange::Delete => Some(Change::Delete),
            SimulatedChange::Restart if rolls_out => pods(None, Template::Changed),
            SimulatedChange::ScaleToZero if has_replicas => pods(Some(0), Template::Same),
            _ => None,
        };
        let Some(change) = change else {
            return Err(ErrorDetail::new(
                "INVALID_INPUT",
                "This kind of object cannot be changed like this.",
                None,
                false,
                None,
            ));
        };
        // The map can be older than the object
        match self.read_summary(target).await {
            Err(e) if e.to_request_state() == RequestState::NotFound => Err(ErrorDetail::new(
                "NOT_FOUND",
                "This object no longer exists. Refresh the map.",
                None,
                false,
                None,
            )),
            Ok(object) if scales_to_zero && object.replicas_desired == Some(0) => Ok(None),
            _ => Ok(Some(self.radius_of(target, change, true).await)),
        }
    }

    async fn radius_of(
        &self,
        target: &ResourceRef,
        change: Change,
        keeps_gpus: bool,
    ) -> BlastRadius {
        let context_id = &target.context_id;
        let namespace = match target.kind.as_str() {
            "Namespace" => Some(target.name.clone()),
            _ => target.namespace.clone(),
        };
        let scope = match &namespace {
            Some(namespace) => NamespaceScope::Single {
                namespace: namespace.clone(),
            },
            None => NamespaceScope::AllNamespaces,
        };
        let reads = KINDS.iter().map(|(group, plural, name)| {
            let scope = &scope;
            async move {
                (
                    *name,
                    self.list_related(context_id, group, plural, scope).await,
                )
            }
        });
        let mut all = Vec::new();
        let mut unread = Vec::new();
        for (name, list) in join_all(reads).await {
            match list {
                Some(list) => all.extend(list),
                None => unread.push(name.to_string()),
            }
        }
        let mut result = blast_radius(target, change, &all);
        let may_need_gpus = gpu_need(target, change, &all).is_some() || uses_devices(target, &all);
        if keeps_gpus && may_need_gpus {
            // A GPU can be held from any namespace
            let scopes = (NamespaceScope::ClusterScoped, NamespaceScope::AllNamespaces);
            let (mut nodes, mut pods, slices) = tokio::join!(
                self.list_related(context_id, "", "nodes", &scopes.0),
                self.list_related(context_id, "", "pods", &scopes.1),
                self.read_slices(context_id, None),
            );
            let node_list = nodes.as_deref_mut().unwrap_or_default();
            let pod_list = pods.as_deref_mut().unwrap_or_default();
            let need = gpu_need(target, change, &all);
            let is_likely = waits_for_devices(node_list, pod_list)
                || need.is_some_and(|need| !need.is_offered_by(node_list));
            let devices = self
                .read_devices(
                    context_id,
                    slices,
                    (node_list, pod_list),
                    &scopes.1,
                    is_likely,
                )
                .await;
            devices.add_to(node_list, pod_list);
            devices.add_to(&mut [], &mut all);
            let unread_devices: Vec<_> = devices.unread.into_iter().map(|u| u.resource).collect();
            // What a Pod needs can now come from its claims
            let need = gpu_need(target, change, &all);
            result.warnings = need
                .and_then(|need| {
                    gpu_warning(&need, nodes.as_deref(), pods.as_deref(), &unread_devices)
                })
                .into_iter()
                .collect();
        }
        result.unread = unread;
        result.namespace = namespace;
        result
    }

    /// `None` if the list could not be read, and empty if the cluster does not have this kind.
    async fn list_related(
        &self,
        context_id: &ContextId,
        group: &str,
        plural: &str,
        scope: &NamespaceScope,
    ) -> Option<Vec<ResourceSummary>> {
        let (descriptor, discovered) = {
            let contexts = self.contexts.read().await;
            let context = contexts.get(context_id)?;
            let mut all = context.descriptors.iter();
            let found = all.find(|d| d.group == group && d.plural == plural);
            (found.cloned(), context.descriptors_discovered)
        };
        match descriptor {
            Some(descriptor) => self.read_list(context_id, &descriptor, scope).await.ok(),
            None => discovered.then(Vec::new),
        }
    }

    /// Reads a list only for one answer. A failure does not change what other views show.
    pub(crate) async fn read_list(
        &self,
        context_id: &ContextId,
        descriptor: &ApiResourceDescriptor,
        scope: &NamespaceScope,
    ) -> Result<Vec<ResourceSummary>, ErrorDetail> {
        if self.demo_clusters.read().await.contains_key(context_id) {
            let (plural, version) = (&descriptor.plural, Some(descriptor.api_version.as_str()));
            let list = self.list_resources(context_id, Generation(0), plural, version, scope);
            let list = list.await;
            return match list.data.filter(|_| list.state == RequestState::Live) {
                Some(items) => Ok(items),
                None => Err(list.error.unwrap_or_else(unreadable_error)),
            };
        }
        let client = self.get_or_build_client(context_id).await;
        let client = client.map_err(|e| e.to_error_detail())?;
        let list = list_dynamic_resources(&client, context_id, descriptor, scope);
        list.await.map_err(|e| e.to_error_detail())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wackops_domain::{ContextId, DiffLineKind, RbacVerdict, ResourceRef, SemanticDiffLine};

    fn change(kind: &str, paths: &[(&str, Option<&str>)]) -> Option<Change> {
        change_by(MutationKind::ApplyYaml, "apps/v1", kind, paths)
    }

    fn preview_of(
        mutation_kind: MutationKind,
        api_version: &str,
        kind: &str,
        paths: &[(&str, Option<&str>)],
    ) -> (MutationRequest, ActionPreview) {
        let context_id = ContextId::new("c");
        let target = ResourceRef {
            context_id: context_id.clone(),
            api_version: api_version.into(),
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
            mutation_kind,
            desired_replicas: Some(3),
            yaml_content: None,
            config_map_data: None,
            target_revision: None,
            preview_id: None,
            ai_attribution: None,
        };
        let line = |(path, new): &(&str, Option<&str>)| SemanticDiffLine {
            kind: match new {
                Some(_) => DiffLineKind::Modified,
                None => DiffLineKind::Removed,
            },
            path: path.to_string(),
            old_value: None,
            new_value: new.map(String::from),
            display: String::new(),
        };
        let preview = ActionPreview {
            preview_id: String::new(),
            context_id,
            target,
            mutation_kind,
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
        (req, preview)
    }

    fn change_by(
        mutation_kind: MutationKind,
        api_version: &str,
        kind: &str,
        paths: &[(&str, Option<&str>)],
    ) -> Option<Change> {
        let (req, preview) = preview_of(mutation_kind, api_version, kind, paths);
        change_of(&req, &preview)
    }

    #[test]
    fn knows_if_an_edit_can_change_the_gpus_of_the_pods() {
        for (path, expected) in [
            ("spec.template.spec.containers[main].image", true),
            ("spec.template.metadata.annotations.restartedAt", true),
            ("spec.template.spec.nodeSelector.pool", true),
            ("spec", false),
            ("spec.template", false),
            ("spec.template.spec", false),
            ("spec.template.spec.containers[1]", false),
            ("spec.template.spec.initContainers", false),
            (
                "spec.template.spec.containers[main].resources.limits.nvidia.com/gpu",
                false,
            ),
        ] {
            let paths = [(path, Some("1"))];
            let (_, preview) = preview_of(MutationKind::ApplyYaml, "apps/v1", "Deployment", &paths);
            assert_eq!(keeps_gpus(&preview), expected, "{path}");
        }
    }

    #[test]
    fn judges_edited_yaml_by_its_changed_fields() {
        let pods = |scale_to, template| Some(Change::Pods { scale_to, template });
        let image = ("spec.template.spec.containers[0].image", Some("api:2"));
        let left_out = ("spec.template.spec.dnsPolicy", None);
        let replicas = ("spec.replicas", Some("0"));
        let strategy = ("spec.strategy.type", Some("Recreate"));
        for (kind, lines, expected) in [
            ("Deployment", vec![image], pods(None, Template::Changed)),
            ("Deployment", vec![replicas], pods(Some(0), Template::Same)),
            (
                "Deployment",
                vec![replicas, image],
                pods(Some(0), Template::Changed),
            ),
            (
                "Deployment",
                vec![left_out, image],
                pods(None, Template::Changed),
            ),
            (
                "Deployment",
                vec![left_out],
                pods(None, Template::MayChange),
            ),
            (
                "Deployment",
                vec![strategy, image],
                pods(None, Template::MayChange),
            ),
            // Left out of the YAML, so nobody knows the new number
            (
                "Deployment",
                vec![("spec.replicas", None)],
                Some(Change::Edit),
            ),
            (
                "Deployment",
                vec![("metadata.labels.a", Some("b"))],
                Some(Change::Edit),
            ),
            // A ReplicaSet uses a new template only for new Pods
            ("ReplicaSet", vec![image], Some(Change::Edit)),
            ("ReplicaSet", vec![replicas], pods(Some(0), Template::Same)),
            // One replica of it can be many Pods
            ("LeaderWorkerSet", vec![replicas, image], Some(Change::Edit)),
            ("Deployment", vec![], None),
        ] {
            assert_eq!(change(kind, &lines), expected, "{kind} {lines:?}");
        }
    }

    #[test]
    fn counts_pods_only_for_the_workloads_of_kubernetes() {
        let lines = [("spec.replicas", Some("3"))];
        let pods = |scale_to, template| Some(Change::Pods { scale_to, template });
        for (mutation, api_version, kind, expected) in [
            (
                MutationKind::Scale,
                "apps/v1",
                "StatefulSet",
                pods(Some(3), Template::Same),
            ),
            (
                MutationKind::Scale,
                "leaderworkerset.x-k8s.io/v1",
                "LeaderWorkerSet",
                Some(Change::Edit),
            ),
            (
                MutationKind::Restart,
                "apps/v1",
                "DaemonSet",
                pods(None, Template::Changed),
            ),
            (
                MutationKind::Restart,
                "serving.kserve.io/v1beta1",
                "InferenceService",
                Some(Change::Edit),
            ),
        ] {
            assert_eq!(
                change_by(mutation, api_version, kind, &lines),
                expected,
                "{kind}"
            );
        }
    }
}
