//! Who can do what in a namespace.

use crate::ai_orchestrator::left_out;
use crate::{WackOpsEngine, is_current};
use std::borrow::Cow;
use std::cmp::Reverse;
use std::collections::BTreeMap;
use wackops_domain::{
    AccessFacts, AccessRule, AccessSubject, ContextId, Generation, NamespaceScope, RequestState,
    ResourceSummary, ScopedResponse,
};

const RBAC: &str = "rbac.authorization.k8s.io";
const MAX_BINDINGS: usize = 60;
const MAX_SUBJECTS: usize = 12;
const MAX_RULES: usize = 10;

/// Kind and name.
type RoleKey<'a> = (&'a str, &'a str);

/// A text for the AI, with the objects that an answer can name as its source.
pub(crate) struct AccessText {
    pub text: String,
    pub refs: Vec<(String, String, Option<String>)>,
}

impl WackOpsEngine {
    /// What the bindings that count in this namespace give, and to whom.
    pub(crate) async fn namespace_access(
        &self,
        context_id: &ContextId,
        generation: Generation,
        namespace: &str,
    ) -> AccessText {
        let version = format!("{RBAC}/v1");
        let here = NamespaceScope::Single {
            namespace: namespace.to_string(),
        };
        let everywhere = NamespaceScope::ClusterScoped;
        let list = |plural, scope| {
            self.list_resources(context_id, generation, plural, Some(&version), scope)
        };
        let (bindings, cluster_bindings, roles, cluster_roles) = tokio::join!(
            list("rolebindings", &here),
            list("clusterrolebindings", &everywhere),
            list("roles", &here),
            list("clusterroles", &everywhere),
        );
        access_text(
            namespace,
            [
                ("RoleBindings", bindings),
                ("ClusterRoleBindings", cluster_bindings),
                ("Roles", roles),
                ("ClusterRoles", cluster_roles),
            ],
        )
    }
}

type Read = ScopedResponse<Vec<ResourceSummary>>;

struct Binding<'a> {
    object: &'a ResourceSummary,
    role: RoleKey<'a>,
    subjects: &'a [AccessSubject],
    powers: Powers,
}

/// What a role gives.
enum Powers {
    /// The rights that matter most, the most dangerous first.
    Known(Vec<&'static str>),
    Missing,
    Unread,
}

impl Binding<'_> {
    /// Name and subjects. No name is followed by a colon, because the redaction takes the text
    /// after `my-token:` for a credential.
    fn describe(&self, max_subjects: usize) -> String {
        let mut names: Vec<String> = self.subjects.iter().map(subject).collect();
        let more = names.len().saturating_sub(max_subjects);
        names.truncate(max_subjects);
        if more > 0 {
            names.push(format!("and {more} more"));
        }
        let name = plain(&self.object.resource_ref.name);
        format!("{name} to {}", names.join(", "))
    }

    /// Kind and name of the role, with the rights that matter most.
    fn describe_role(&self) -> String {
        let role = format!("{} {}", self.role.0, plain(self.role.1));
        match &self.powers {
            Powers::Unread => format!("{role} (its rules could not be read)"),
            Powers::Missing => {
                format!("{role} (does not exist, so it gives nothing until somebody creates it)")
            }
            Powers::Known(marks) if marks.is_empty() => role,
            Powers::Known(marks) => format!("{role} (notable: {})", marks.join(", ")),
        }
    }

    /// The marks in their order, so one dangerous right counts more than several others.
    fn strength(&self) -> Vec<usize> {
        match &self.powers {
            // It can be anything
            Powers::Unread => vec![usize::MAX - 1],
            Powers::Missing => vec![1],
            Powers::Known(marks) => marks
                .iter()
                .map(|mark| match MARKS.iter().position(|known| known == mark) {
                    Some(place) => MARKS.len() + 1 - place,
                    None => usize::MAX,
                })
                .collect(),
        }
    }
}

/// Fewer if there are many bindings, so that a long list does not push out the others.
fn max_subjects(bindings: usize) -> usize {
    if bindings > 20 { 4 } else { MAX_SUBJECTS }
}

/// Kubernetes allows almost any character in these names. One that could look like another part of
/// this text comes in quotes.
fn plain(name: &str) -> Cow<'_, str> {
    let is_plain = |c: char| c.is_alphanumeric() || (c.is_ascii_graphic() && !",;()\"".contains(c));
    if !name.is_empty() && name.chars().all(is_plain) {
        return Cow::Borrowed(name);
    }
    let is_kept = |c: char| c.is_alphanumeric() || (c.is_ascii_graphic() && c != '"');
    let kept: String = name
        .chars()
        .map(|c| if is_kept(c) { c } else { ' ' })
        .collect();
    Cow::Owned(format!("\"{kept}\""))
}

fn plain_list(names: &[String]) -> String {
    let names: Vec<_> = names.iter().map(|name| plain(name)).collect();
    names.join(", ")
}

fn access_text(namespace: &str, reads: [(&str, Read); 4]) -> AccessText {
    let mut lines = vec![
        format!("Access rights in namespace {namespace}, from RBAC"),
        "A RoleBinding gives rights only in this namespace, also if it names a ClusterRole. It gives none on cluster-wide resources such as nodes, except on the namespace itself. A ClusterRoleBinding gives them in every namespace.".to_string(),
        "The notable rights are only the ones that WackOps looks for. Other rules can matter too.".to_string(),
        "Who can start Pods can also use the Secrets and ServiceAccounts of the namespace.".to_string(),
        "Not known from this: who belongs to a group, and rights from elsewhere than RBAC, such as the IAM of a cloud provider.".to_string(),
    ];
    for (kind, read) in &reads {
        if read.state == RequestState::Stale {
            lines.push(format!("{kind}: old, the latest read failed"));
        } else if !is_current(read.state) {
            lines.push(format!("{kind}: could not be read, so this is incomplete"));
        }
    }
    let [has_bindings, _, has_roles, has_cluster_roles] =
        [0, 1, 2, 3].map(|index| is_current(reads[index].1.state));
    let [bindings, cluster_bindings, roles, cluster_roles] =
        reads.map(|(_, read)| read.data.unwrap_or_default());

    let mut rules: BTreeMap<RoleKey, &[AccessRule]> = BTreeMap::new();
    for role in roles.iter().chain(&cluster_roles) {
        if let Some(AccessFacts::Role(found)) = &role.relations.access {
            rules.insert((&role.resource_ref.kind, &role.resource_ref.name), found);
        }
    }
    let read_bindings = |objects, only_in| {
        let mut found = bindings_of(objects, |role| match rules.get(role) {
            Some(rules) => Powers::Known(powers(rules, only_in)),
            None if role.0 == "Role" && has_roles => Powers::Missing,
            None if role.0 == "ClusterRole" && has_cluster_roles => Powers::Missing,
            None => Powers::Unread,
        });
        found.sort_by_key(|binding| Reverse(binding.strength()));
        found
    };
    let here = read_bindings(&bindings, Some(namespace));
    let (own, everywhere): (Vec<_>, Vec<_>) = read_bindings(&cluster_bindings, None)
        .into_iter()
        .partition(|binding| is_of_kubernetes(binding, rules.get(&binding.role).copied()));
    let (strong, weak): (Vec<_>, Vec<_>) = everywhere
        .into_iter()
        .partition(|binding| !binding.strength().is_empty());

    lines.push(format!(
        "RoleBindings, only in this namespace ({}):",
        here.len()
    ));
    if here.is_empty() && has_bindings {
        lines.push("  - none, as for a namespace that does not exist".to_string());
    }
    for binding in here.iter().take(MAX_BINDINGS) {
        lines.push(format!(
            "  - RoleBinding {} gives {}",
            binding.describe(max_subjects(here.len())),
            binding.describe_role()
        ));
    }
    lines.extend(left_out(here.len(), MAX_BINDINGS));

    lines.push(format!(
        "ClusterRoleBindings, in every namespace, with notable, unknown or missing roles ({}), strongest first:",
        strong.len()
    ));
    for same_role in by_role(&strong[..strong.len().min(MAX_BINDINGS)]) {
        let given: Vec<String> = same_role
            .iter()
            .map(|b| b.describe(max_subjects(strong.len())))
            .collect();
        lines.push(format!(
            "  - {} is given by {}",
            same_role[0].describe_role(),
            given.join("; ")
        ));
    }
    lines.extend(left_out(strong.len(), MAX_BINDINGS));
    if !weak.is_empty() {
        let given: Vec<String> = weak
            .iter()
            .take(MAX_BINDINGS)
            .map(|b| b.describe(max_subjects(weak.len())))
            .collect();
        lines.push(format!(
            "ClusterRoleBindings, in every namespace, without notable rights ({}): {}",
            weak.len(),
            given.join("; ")
        ));
        lines.extend(left_out(weak.len(), MAX_BINDINGS));
    }
    if !own.is_empty() {
        lines.push(format!(
            "Not listed: {} default bindings of Kubernetes for its own parts (system:...)",
            own.len()
        ));
    }

    let listed = || {
        [&here, &strong, &weak]
            .into_iter()
            .flat_map(|all| all.iter().take(MAX_BINDINGS))
    };
    lines.push("Rules of these roles:".to_string());
    let mut shown: Vec<RoleKey> = Vec::new();
    for Binding { role, .. } in listed() {
        let Some(rules) = rules.get(role).filter(|_| !shown.contains(role)) else {
            continue;
        };
        shown.push(*role);
        lines.push(format!("  - {} {}", role.0, plain(role.1)));
        if rules.is_empty() {
            lines.push("    - none".to_string());
        }
        lines.extend(
            rules
                .iter()
                .take(MAX_RULES)
                .map(|r| format!("    - {}", rule(r))),
        );
        lines.extend(left_out(rules.len(), MAX_RULES).map(|more| format!("  {more}")));
    }

    let objects = listed().map(|binding| {
        let object = &binding.object.resource_ref;
        (
            object.kind.clone(),
            object.name.clone(),
            object.namespace.clone(),
        )
    });
    let roles = shown.iter().map(|(kind, name)| {
        let namespace = (*kind == "Role").then(|| namespace.to_string());
        (kind.to_string(), name.to_string(), namespace)
    });
    let refs = objects.chain(roles).collect();
    AccessText {
        text: lines.join("\n"),
        refs,
    }
}

/// The ones that give rights to somebody.
fn bindings_of<'a>(
    objects: &'a [ResourceSummary],
    powers_of: impl Fn(&RoleKey<'a>) -> Powers,
) -> Vec<Binding<'a>> {
    let all = objects
        .iter()
        .filter_map(|object| match &object.relations.access {
            Some(AccessFacts::Binding {
                role_kind,
                role_name,
                subjects,
            }) if !subjects.is_empty() => {
                let role = (role_kind.as_str(), role_name.as_str());
                Some(Binding {
                    object,
                    role,
                    subjects,
                    powers: powers_of(&role),
                })
            }
            _ => None,
        });
    all.collect()
}

/// Puts bindings of the same role together, in the order in which the roles come first.
fn by_role<'a, 'b>(bindings: &'b [Binding<'a>]) -> Vec<Vec<&'b Binding<'a>>> {
    let mut groups: Vec<Vec<&Binding>> = Vec::new();
    for binding in bindings {
        match groups
            .iter_mut()
            .find(|group| group[0].role == binding.role)
        {
            Some(group) => group.push(binding),
            None => groups.push(vec![binding]),
        }
    }
    groups
}

/// The controllers of Kubernetes. Each has a ServiceAccount in kube-system, and a role and a binding
/// with the name `system:controller:...`. One that is missing here is listed like any other.
const CONTROLLERS: &[&str] = &[
    "attachdetach-controller",
    "certificate-controller",
    "clusterrole-aggregation-controller",
    "cronjob-controller",
    "daemon-set-controller",
    "deployment-controller",
    "device-taint-eviction-controller",
    "disruption-controller",
    "endpoint-controller",
    "endpointslice-controller",
    "endpointslicemirroring-controller",
    "ephemeral-volume-controller",
    "expand-controller",
    "generic-garbage-collector",
    "horizontal-pod-autoscaler",
    "job-controller",
    "kube-apiserver-serving-clustertrustbundle-publisher",
    "legacy-service-account-token-cleaner",
    "namespace-controller",
    "node-controller",
    "persistent-volume-binder",
    "pod-garbage-collector",
    "podcertificaterequestcleaner",
    "pv-protection-controller",
    "pvc-protection-controller",
    "replicaset-controller",
    "replication-controller",
    "resource-claim-controller",
    "resourcequota-controller",
    "root-ca-cert-publisher",
    "route-controller",
    "selinux-warning-controller",
    "service-account-controller",
    "service-cidrs-controller",
    "service-controller",
    "statefulset-controller",
    "storage-version-migrator-controller",
    "ttl-after-finished-controller",
    "ttl-controller",
    "validatingadmissionpolicy-status-controller",
    "volumeattributesclass-protection-controller",
];

/// Whether it is one of the bindings that Kubernetes makes in every cluster, and nobody gave it to
/// more than its own parts. Anybody who may create bindings can use the same label and prefix, so
/// only the exact names, roles and subjects count.
fn is_of_kubernetes(binding: &Binding, rules: Option<&[AccessRule]>) -> bool {
    let object = binding.object;
    let name = object.resource_ref.name.as_str();
    let label = object.labels.get("kubernetes.io/bootstrapping");
    let does_everything = matches!(&binding.powers, Powers::Known(marks) if marks == &[EVERYTHING]);
    if label.is_none_or(|value| value != "rbac-defaults")
        || binding.role != ("ClusterRole", name)
        || does_everything
    {
        return false;
    }
    // What everybody may do: read the version and the API, and ask for their own rights
    let is_harmless = rules.is_some_and(|rules| {
        rules.iter().all(|rule| {
            let only = |allowed: &[&str]| rule.verbs.iter().all(|v| allowed.contains(&v.as_str()));
            let asks_about_itself =
                || only(&["create"]) && rule.resources.iter().all(|r| r.starts_with("selfsubject"));
            let reads_bundles =
                || only(&["get", "list", "watch"]) && rule.resources == ["clustertrustbundles"];
            match rule.urls.as_slice() {
                [] => asks_about_itself() || reads_bundles(),
                urls => only(&["get"]) && urls.iter().all(|url| url != "*" && url != "/*"),
            }
        })
    });
    let controller = name.strip_prefix("system:controller:");
    binding.subjects.iter().all(|subject| {
        let namespace = subject.namespace.as_deref().unwrap_or_default();
        match (name, &*subject.kind, &*subject.name) {
            (_, "ServiceAccount", account) if controller == Some(account) => {
                namespace == "kube-system" && CONTROLLERS.contains(&account)
            }
            ("system:kube-dns", "ServiceAccount", "kube-dns") => namespace == "kube-system",
            (
                "system:kube-scheduler" | "system:volume-scheduler",
                "User",
                "system:kube-scheduler",
            )
            | ("system:kube-controller-manager", "User", "system:kube-controller-manager")
            | ("system:node-proxier", "User", "system:kube-proxy")
            | ("system:monitoring", "Group", "system:monitoring") => true,
            (
                "system:basic-user" | "system:discovery" | "system:public-info-viewer",
                "Group",
                "system:authenticated" | "system:unauthenticated",
            )
            | (
                "system:cluster-trust-bundle-discovery" | "system:service-account-issuer-discovery",
                "Group",
                "system:serviceaccounts",
            ) => is_harmless,
            _ => false,
        }
    })
}

/// Who belongs to a group that Kubernetes itself gives to users.
fn group_meaning(name: &str) -> Option<String> {
    Some(match name {
        "system:masters" => "administrators, RBAC does not limit them".into(),
        "system:authenticated" => "everybody who is logged in, and every ServiceAccount".into(),
        "system:unauthenticated" => "everybody, also without a login".into(),
        "system:serviceaccounts" => "every ServiceAccount of the cluster".into(),
        _ => {
            let namespace = name.strip_prefix("system:serviceaccounts:")?;
            format!("every ServiceAccount of namespace {}", plain(namespace))
        }
    })
}

fn subject(subject: &AccessSubject) -> String {
    let AccessSubject {
        kind,
        name,
        namespace,
    } = subject;
    let shown = plain(name);
    let meaning = match kind.as_str() {
        "ServiceAccount" => {
            let namespace = plain(namespace.as_deref().unwrap_or_default());
            return format!("ServiceAccount {namespace}/{shown}");
        }
        "Group" => group_meaning(name),
        _ if name == "system:anonymous" => Some("everybody, also without a login".into()),
        _ => name
            .strip_prefix("system:serviceaccount:")
            .map(|_| "a ServiceAccount, as namespace and name".into()),
    };
    match meaning {
        Some(meaning) => format!("{kind} {shown} ({meaning})"),
        None => format!("{kind} {shown}"),
    }
}

fn rule(rule: &AccessRule) -> String {
    let verbs = plain_list(&rule.verbs);
    if !rule.urls.is_empty() {
        return format!("{verbs} on the URLs {}", plain_list(&rule.urls));
    }
    let groups: Vec<_> = rule
        .groups
        .iter()
        .map(|group| match group.is_empty() {
            true => "core".into(),
            false => plain(group),
        })
        .collect();
    let only = match rule.names.is_empty() {
        true => String::new(),
        false => format!(", only those named {}", plain_list(&rule.names)),
    };
    let resources = plain_list(&rule.resources);
    format!("{verbs} on {resources} ({}){only}", groups.join(", "))
}

const EVERYTHING: &str = "can do everything";

/// Rights that matter most for security, in plain words. The most dangerous ones come first.
const MARKS: [&str; 14] = [
    "can change access rights",
    "can act as somebody else",
    "can create tokens of ServiceAccounts",
    "can approve certificates, which can be logins",
    "can read and change what others send to the API server",
    "can reach every Pod through the kubelet of its node",
    "can run commands in Pods",
    "can start or change Pods",
    "can read Secrets",
    "can delete objects of every kind",
    "can change or delete namespaces",
    "can change or delete this namespace",
    "may run commands in Pods",
    "can read some Secrets by name",
];

/// The `MARKS` of a role. In a RoleBinding it counts `only_in` one namespace, and gives nothing on
/// resources that belong to none, except on this namespace itself.
fn powers(rules: &[AccessRule], only_in: Option<&str>) -> Vec<&'static str> {
    const WRITE: &[&str] = &["create", "update", "patch"];
    const CHANGE: &[&str] = &["update", "patch"];
    const READ: &[&str] = &["get", "list", "watch"];
    const CERTIFICATES: &str = "certificates.k8s.io";
    const WEBHOOKS: &str = "admissionregistration.k8s.io";
    const WORKLOADS: &[(&str, &str)] = &[
        ("", "pods"),
        ("", "replicationcontrollers"),
        ("apps", "deployments"),
        ("apps", "statefulsets"),
        ("apps", "daemonsets"),
        ("apps", "replicasets"),
        ("batch", "jobs"),
        ("batch", "cronjobs"),
    ];
    let allowed = |verbs: &[&str], group: &str, resource: &str| {
        rules.iter().any(|rule| {
            // A new object has no name yet when Kubernetes checks the rights
            let has_no_create = !rule.names.is_empty() && !resource.contains('/');
            let verbs: Vec<&str> = verbs
                .iter()
                .copied()
                .filter(|verb| !(has_no_create && *verb == "create"))
                .collect();
            rule.allows(&verbs, group, resource)
        })
    };
    let unnamed = |verbs: &[&str], group: &str, resource: &str| {
        let mut all = rules.iter().filter(|rule| rule.names.is_empty());
        all.any(|rule| rule.allows(verbs, group, resource))
    };
    let is_all = |list: &[String]| list.iter().any(|item| item == "*");
    let does_all = |rule: &AccessRule| {
        rule.names.is_empty()
            && is_all(&rule.verbs)
            && is_all(&rule.groups)
            && is_all(&rule.resources)
    };
    if rules.iter().any(does_all) {
        return vec![EVERYTHING];
    }
    let in_cluster = only_in.is_none();
    let acts_as = |who| allowed(&["impersonate"], "", who);
    let shells = |verbs| {
        let mut ways = ["pods/exec", "pods/attach"].iter();
        ways.any(|way| allowed(verbs, "", way))
    };
    let changes_webhooks = ["mutating", "validating"].iter().any(|kind| {
        let resource = format!("{kind}webhookconfigurations");
        allowed(WRITE, WEBHOOKS, &resource)
    });
    let changes_namespaces = |rule: &AccessRule| {
        let counts = |name: &str| rule.names.is_empty() || rule.names.iter().any(|n| n == name);
        only_in.is_none_or(counts) && rule.allows(&["update", "patch", "delete"], "", "namespaces")
    };
    let changes_namespaces = rules.iter().any(changes_namespaces);
    let has: [bool; MARKS.len()] = [
        allowed(WRITE, RBAC, "rolebindings")
            || allowed(WRITE, RBAC, "roles")
            || (in_cluster
                && (allowed(WRITE, RBAC, "clusterrolebindings")
                    || allowed(WRITE, RBAC, "clusterroles"))),
        acts_as("serviceaccounts") || (in_cluster && (acts_as("users") || acts_as("groups"))),
        allowed(&["create"], "", "serviceaccounts/token"),
        in_cluster
            && allowed(CHANGE, CERTIFICATES, "certificatesigningrequests/approval")
            && allowed(&["approve"], CERTIFICATES, "signers"),
        in_cluster && changes_webhooks,
        in_cluster && allowed(&["create", "get"], "", "nodes/proxy"),
        shells(&["create"]) || allowed(CHANGE, "", "pods/ephemeralcontainers"),
        WORKLOADS
            .iter()
            .any(|(group, kind)| allowed(WRITE, group, kind)),
        unnamed(READ, "", "secrets"),
        unnamed(&["delete", "deletecollection"], "*", "*"),
        in_cluster && changes_namespaces,
        !in_cluster && changes_namespaces,
        // Older versions of Kubernetes allow it with this right too
        !shells(&["create"]) && shells(&["get"]),
        !unnamed(READ, "", "secrets") && allowed(READ, "", "secrets"),
    ];
    let marks = MARKS.into_iter().zip(has);
    marks
        .filter_map(|(mark, has)| has.then_some(mark))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{
        ai_profile, finish_http_response, prod_kubeconfig, read_complete_http_request,
    };
    use serde_json::{Value, json};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use tokio::net::TcpListener;
    use wackops_domain::{AiTaskKind, PrepareAiPromptRequest};

    fn role(kind: &str, name: &str, rules: Value) -> Value {
        json!({ "kind": kind, "metadata": { "name": name, "uid": format!("{kind}-{name}") }, "rules": rules })
    }

    fn binding(name: &str, role: (&str, &str), subjects: Value) -> Value {
        json!({
            "metadata": { "name": name, "uid": name },
            "roleRef": { "kind": role.0, "name": role.1 }, "subjects": subjects
        })
    }

    fn of_kubernetes(mut binding: Value) -> Value {
        binding["metadata"]["labels"] = json!({ "kubernetes.io/bootstrapping": "rbac-defaults" });
        binding
    }

    fn rights(verbs: &[&str], group: &str, resources: &[&str]) -> Value {
        json!({ "verbs": verbs, "apiGroups": [group], "resources": resources })
    }

    struct Connected {
        engine: WackOpsEngine,
        context: ContextId,
        generation: Generation,
        is_lost: Arc<AtomicBool>,
    }

    /// Serves these lists, and forbids any other. It answers nothing once it `is_lost`.
    async fn connect(lists: [Option<Vec<Value>>; 4]) -> Connected {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let is_lost = Arc::new(AtomicBool::new(false));
        let lost = Arc::clone(&is_lost);
        tokio::spawn(async move {
            let paths = [
                "/namespaces/argocd/rolebindings",
                "/v1/clusterrolebindings",
                "/namespaces/argocd/roles",
                "/v1/clusterroles",
            ];
            while let Ok((mut socket, _)) = listener.accept().await {
                let Some(request) = read_complete_http_request(&mut socket).await else {
                    continue;
                };
                if lost.load(Ordering::SeqCst) {
                    continue;
                }
                let path = request.split([' ', '?']).nth(1).unwrap_or("");
                let found = paths.iter().position(|end| path.ends_with(end));
                let (status, body) = match found.and_then(|index| lists[index].as_ref()) {
                    Some(items) => (
                        "200 OK",
                        json!({ "apiVersion": "v1", "kind": "List", "metadata": {}, "items": items }),
                    ),
                    None => (
                        "403 Forbidden",
                        json!({ "apiVersion": "v1", "kind": "Status", "metadata": {}, "status": "Failure",
                            "reason": "Forbidden", "message": "access is forbidden", "code": 403 }),
                    ),
                };
                let body = body.to_string();
                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                finish_http_response(&mut socket, &response).await;
            }
        });
        let engine = WackOpsEngine::new_for_test();
        let context = ContextId::new("prod");
        engine.apply_kubeconfigs(prod_kubeconfig(&url)).await;
        let (generation, _, _) = engine.select_context(context.clone()).await;
        Connected {
            engine,
            context,
            generation,
            is_lost,
        }
    }

    impl Connected {
        async fn access(&self) -> AccessText {
            self.engine
                .namespace_access(&self.context, self.generation, "argocd")
                .await
        }
    }

    fn group(name: &str) -> Value {
        json!([{ "kind": "Group", "name": name }])
    }

    fn account(namespace: &str, name: &str) -> Value {
        json!([{ "kind": "ServiceAccount", "namespace": namespace, "name": name }])
    }

    fn some_lists() -> [Option<Vec<Value>>; 4] {
        let secrets = rights(&["get"], "", &["secrets"]);
        let mut pods = rights(&["get", "list"], "", &["pods"]);
        pods["resourceNames"] = json!(["web"]);
        let nodes = rights(&["get"], "", &["nodes/proxy"]);
        [
            Some(vec![
                binding(
                    "deployers",
                    ("ClusterRole", "ops"),
                    json!([
                        { "kind": "Group", "name": "devs" }, { "kind": "User", "name": "anna" }
                    ]),
                ),
                binding("lost", ("Role", "gone"), group("devs")),
                binding("nobody", ("Role", "viewer"), json!([])),
                binding("viewers", ("Role", "viewer"), account("ci", "bot")),
                binding("without", ("Role", "empty"), account("ci", "bot")),
            ]),
            Some(vec![
                of_kubernetes(binding(
                    "cluster-admin",
                    ("ClusterRole", "cluster-admin"),
                    group("system:masters"),
                )),
                binding(
                    "metrics",
                    ("ClusterRole", "ops"),
                    account("monitoring", "agent"),
                ),
                of_kubernetes(binding(
                    "system:discovery",
                    ("ClusterRole", "system:discovery"),
                    group("system:authenticated"),
                )),
                of_kubernetes(binding(
                    "system:controller:job-controller",
                    ("ClusterRole", "system:controller:job-controller"),
                    account("kube-system", "job-controller"),
                )),
                of_kubernetes(binding(
                    "system:moved",
                    ("ClusterRole", "ops"),
                    account("ci", "bot"),
                )),
                of_kubernetes(binding(
                    "system:opened",
                    ("ClusterRole", "ops"),
                    group("system:authenticated"),
                )),
                of_kubernetes(binding(
                    "system:stolen",
                    ("ClusterRole", "ops"),
                    json!([{ "kind": "User", "name": "mallory" }]),
                )),
                binding(
                    "system:own",
                    ("ClusterRole", "basic"),
                    account("kube-system", "other"),
                ),
            ]),
            Some(vec![
                role("Role", "empty", json!([])),
                role("Role", "viewer", json!([pods])),
            ]),
            Some(vec![
                role(
                    "ClusterRole",
                    "basic",
                    json!([{ "verbs": ["get"], "nonResourceURLs": ["/version"] }]),
                ),
                role(
                    "ClusterRole",
                    "cluster-admin",
                    json!([rights(&["*"], "*", &["*"])]),
                ),
                role(
                    "ClusterRole",
                    "system:discovery",
                    json!([{ "verbs": ["get"], "nonResourceURLs": ["/version"] }]),
                ),
                role(
                    "ClusterRole",
                    "system:controller:job-controller",
                    json!([secrets.clone()]),
                ),
                role("ClusterRole", "ops", json!([secrets, nodes])),
            ]),
        ]
    }

    #[tokio::test]
    async fn tells_who_can_do_what_in_a_namespace() {
        let AccessText { text, refs } = connect(some_lists()).await.access().await;
        let lines: Vec<&str> = text.lines().skip(5).collect();
        assert_eq!(
            lines,
            [
                "RoleBindings, only in this namespace (4):",
                "  - RoleBinding deployers to Group devs, User anna gives ClusterRole ops (notable: can read Secrets)",
                "  - RoleBinding lost to Group devs gives Role gone (does not exist, so it gives nothing until somebody creates it)",
                "  - RoleBinding viewers to ServiceAccount ci/bot gives Role viewer",
                "  - RoleBinding without to ServiceAccount ci/bot gives Role empty",
                "ClusterRoleBindings, in every namespace, with notable, unknown or missing roles (5), strongest first:",
                "  - ClusterRole cluster-admin (notable: can do everything) is given by cluster-admin to Group system:masters (administrators, RBAC does not limit them)",
                "  - ClusterRole ops (notable: can reach every Pod through the kubelet of its node, can read Secrets) is given by metrics to ServiceAccount monitoring/agent; system:moved to ServiceAccount ci/bot; system:opened to Group system:authenticated (everybody who is logged in, and every ServiceAccount); system:stolen to User mallory",
                "ClusterRoleBindings, in every namespace, without notable rights (1): system:own to ServiceAccount kube-system/other",
                "Not listed: 2 default bindings of Kubernetes for its own parts (system:...)",
                "Rules of these roles:",
                "  - ClusterRole ops",
                "    - get on secrets (core)",
                "    - get on nodes/proxy (core)",
                "  - Role viewer",
                "    - get, list on pods (core), only those named web",
                "  - Role empty",
                "    - none",
                "  - ClusterRole cluster-admin",
                "    - * on * (*)",
                "  - ClusterRole basic",
                "    - get on the URLs /version",
            ]
        );
        let has = |kind: &str, name: &str, namespace: Option<&str>| {
            refs.contains(&(kind.into(), name.into(), namespace.map(String::from)))
        };
        assert!(has("ClusterRoleBinding", "metrics", None));
        assert!(has("Role", "viewer", Some("argocd")));
        assert!(!has("Role", "gone", Some("argocd")));
    }

    /// The text if this is the only ClusterRoleBinding. The role that it names has these rules.
    async fn with_cluster_binding(binding: Value, rules: Value) -> String {
        let mut lists = some_lists();
        let name = binding["roleRef"]["name"].as_str().unwrap();
        lists[3] = Some(vec![role("ClusterRole", name, rules)]);
        lists[1] = Some(vec![binding]);
        connect(lists).await.access().await.text
    }

    #[tokio::test]
    async fn no_binding_can_pass_for_a_default_one() {
        let user = |name: &str| json!([{ "kind": "User", "name": name }]);
        let job = "system:controller:job-controller";
        let secrets = || json!([rights(&["get"], "", &["secrets"])]);
        let everything = || json!([rights(&["*"], "*", &["*"])]);
        let asks = || {
            json!([rights(
                &["create"],
                "authorization.k8s.io",
                &["selfsubjectaccessreviews"]
            )])
        };
        let anonymous = "User system:anonymous (everybody, also without a login)";
        for (name, role, subjects, rules, shown) in [
            (job, job, user("system:anonymous"), secrets(), anonymous),
            (
                job,
                job,
                account("kube-system", "job-controller"),
                everything(),
                "ServiceAccount kube-system/job-controller",
            ),
            (
                job,
                job,
                account("kube-system", "default"),
                secrets(),
                "ServiceAccount kube-system/default",
            ),
            (
                job,
                job,
                account("kube-system", "node-controller"),
                secrets(),
                "ServiceAccount kube-system/node-controller",
            ),
            (
                job,
                job,
                account("ci", "job-controller"),
                secrets(),
                "ServiceAccount ci/job-controller",
            ),
            (
                job,
                "nearly",
                account("kube-system", "job-controller"),
                secrets(),
                "ServiceAccount kube-system/job-controller",
            ),
            (
                "system:controller:default",
                "system:controller:default",
                account("kube-system", "default"),
                secrets(),
                "ServiceAccount kube-system/default",
            ),
            (
                "system:x:tiller",
                "system:x:tiller",
                account("kube-system", "tiller"),
                secrets(),
                "ServiceAccount kube-system/tiller",
            ),
            (
                "system:nodes-too",
                "system:nodes-too",
                group("system:nodes"),
                secrets(),
                "Group system:nodes",
            ),
            (
                "system:kube-dns",
                "system:kube-dns",
                account("ci", "kube-dns"),
                secrets(),
                "ServiceAccount ci/kube-dns",
            ),
            (
                "system:monitoring",
                "system:monitoring",
                user("system:serviceaccount:ci:bot"),
                secrets(),
                "User system:serviceaccount:ci:bot (a ServiceAccount, as namespace and name)",
            ),
            (
                "system:discovery",
                "system:discovery",
                group("system:authenticated"),
                secrets(),
                "Group system:authenticated (everybody who is logged in, and every ServiceAccount)",
            ),
            (
                "system:discovery",
                "system:discovery",
                group("system:serviceaccounts:ci"),
                asks(),
                "Group system:serviceaccounts:ci (every ServiceAccount of namespace ci)",
            ),
        ] {
            let found = of_kubernetes(binding(name, ("ClusterRole", role), subjects));
            let text = with_cluster_binding(found, rules).await;
            assert!(text.contains(&format!("{name} to {shown}\n")), "{text}");
            assert!(!text.contains("Not listed"), "{text}");
        }
        // Rules that somebody added for everybody
        let discovery = "system:discovery";
        for rule in [
            rights(
                &["get", "update"],
                "certificates.k8s.io",
                &["clustertrustbundles"],
            ),
            rights(&["*"], "authentication.k8s.io", &["*"]),
            rights(&["create"], "authentication.k8s.io", &["tokenreviews"]),
            rights(
                &["create", "delete"],
                "authorization.k8s.io",
                &["selfsubjectaccessreviews"],
            ),
            json!({ "verbs": ["get"], "nonResourceURLs": ["/version", "*"] }),
            json!({ "verbs": ["get"], "nonResourceURLs": ["/*"] }),
            json!({ "verbs": ["get", "post"], "nonResourceURLs": ["/version"] }),
        ] {
            let found = binding(
                discovery,
                ("ClusterRole", discovery),
                group("system:authenticated"),
            );
            let text = with_cluster_binding(of_kubernetes(found), json!([rule])).await;
            assert!(!text.contains("Not listed"), "{rule}: {text}");
        }
        // A real one with one more subject
        let mut subjects = account("kube-system", "job-controller");
        let more = user("mallory")[0].clone();
        subjects.as_array_mut().unwrap().push(more);
        let found = of_kubernetes(binding(job, ("ClusterRole", job), subjects));
        let text = with_cluster_binding(found, secrets()).await;
        assert!(text.contains("User mallory"), "{text}");
        let scheduler = "system:kube-scheduler";
        let bundles = json!([rights(
            &["list"],
            "certificates.k8s.io",
            &["clustertrustbundles"]
        )]);
        for (name, subjects, rules) in [
            (scheduler, user(scheduler), secrets()),
            (job, account("kube-system", "job-controller"), secrets()),
            (
                "system:kube-dns",
                account("kube-system", "kube-dns"),
                secrets(),
            ),
            ("system:node-proxier", user("system:kube-proxy"), secrets()),
            ("system:basic-user", group("system:authenticated"), asks()),
            (
                "system:cluster-trust-bundle-discovery",
                group("system:serviceaccounts"),
                bundles,
            ),
        ] {
            let found = binding(name, ("ClusterRole", name), subjects);
            let text = with_cluster_binding(of_kubernetes(found.clone()), rules.clone()).await;
            assert!(text.contains("Not listed: 1 default bindings"), "{text}");
            let text = with_cluster_binding(found, rules).await;
            assert!(!text.contains("Not listed"), "{text}");
        }
    }

    #[tokio::test]
    async fn the_most_dangerous_roles_come_first() {
        let mut lists = some_lists();
        let roles = lists[3].as_mut().unwrap();
        let change = rights(&["patch"], RBAC, &["clusterroles"]);
        roles.push(role("ClusterRole", "changer", json!([change])));
        lists[1] = Some(
            ["gone", "ops", "changer", "cluster-admin"]
                .iter()
                .enumerate()
                .map(|(n, name)| binding(&format!("b{n}"), ("ClusterRole", name), group("devs")))
                .collect(),
        );
        let order = |text: &str| {
            let given = text.lines().filter(|line| line.contains(" is given by "));
            let names = given.map(|line| line.split(' ').nth(4).unwrap().to_string());
            names.collect::<Vec<_>>()
        };
        let text = connect(lists.clone()).await.access().await.text;
        let expected = ["cluster-admin", "changer", "ops", "gone"];
        assert_eq!(order(&text), expected, "{text}");
        lists[3] = None;
        let text = connect(lists).await.access().await.text;
        assert_eq!(order(&text).len(), 4, "{text}");
        assert!(
            !text.contains("does not exist, so it gives nothing until somebody creates it) is"),
            "{text}"
        );
    }

    #[tokio::test]
    async fn a_name_cannot_pass_for_another_part_of_the_text() {
        let mut lists = some_lists();
        let name = "x\n  - RoleBinding fake to Group all gives Role \"everything\"";
        let subjects = json!([
            { "kind": "User", "name": "anna,Group" }, { "kind": "User", "name": "Zoë" }
        ]);
        lists[0] = Some(vec![binding(name, ("Role", "a (notable"), subjects)]);
        let text = connect(lists).await.access().await.text;
        let line = "  - RoleBinding \"x   - RoleBinding fake to Group all gives Role  everything \" to User \"anna,Group\", User Zoë gives Role \"a (notable\" (does not exist, so it gives nothing until somebody creates it)";
        assert!(text.lines().any(|found| found == line), "{text}");
    }

    #[tokio::test]
    async fn no_bindings_can_mean_that_the_namespace_does_not_exist() {
        let note = "(0):\n  - none, as for a namespace that does not exist\n";
        let mut lists = some_lists();
        lists[0] = Some(vec![]);
        let text = connect(lists.clone()).await.access().await.text;
        assert!(text.contains(note), "{text}");
        lists[0] = None;
        let text = connect(lists).await.access().await.text;
        assert!(!text.contains(note), "{text}");
    }

    #[tokio::test]
    async fn names_what_could_not_be_read() {
        let mut lists = some_lists();
        (lists[1], lists[3]) = (None, None);
        let text = connect(lists).await.access().await.text;
        for kind in ["ClusterRoleBindings", "ClusterRoles"] {
            let note = format!("\n{kind}: could not be read, so this is incomplete\n");
            assert!(text.contains(&note), "{text}");
        }
        assert!(!text.contains("\nRoles: could"), "{text}");
        let unknown = "deployers to Group devs, User anna gives ClusterRole ops (its rules could not be read)";
        assert!(text.contains(unknown), "{text}");
        let missing = "lost to Group devs gives Role gone (does not exist";
        assert!(text.contains(missing), "{text}");
    }

    #[tokio::test]
    async fn says_that_an_earlier_answer_is_old() {
        let connected = connect(some_lists()).await;
        connected.access().await;
        connected.is_lost.store(true, Ordering::SeqCst);
        let text = connected.access().await.text;
        assert!(
            text.contains("\nRoles: old, the latest read failed\n"),
            "{text}"
        );
        assert!(
            text.contains("viewers to ServiceAccount ci/bot gives Role viewer\n"),
            "{text}"
        );
        // It can exist by now
        let unknown = "gives Role gone (its rules could not be read)";
        assert!(text.contains(unknown), "{text}");
    }

    #[test]
    fn a_role_of_another_product_has_no_access_rules() {
        let object = json!({ "rules": [] });
        for (version, known) in [
            ("rbac.authorization.k8s.io/v1", true),
            ("example.com/v1", false),
        ] {
            let facts = wackops_kube::access::access_facts(version, "Role", &object);
            assert_eq!(facts.is_some(), known, "{version}");
        }
    }

    #[tokio::test]
    async fn long_lists_say_what_is_left_out() {
        let many =
            |count: usize, make: &dyn Fn(usize) -> Value| (0..count).map(make).collect::<Vec<_>>();
        let users = Value::from(many(
            14,
            &|n| json!({ "kind": "User", "name": format!("u{n}") }),
        ));
        let rules = Value::from(many(13, &|n| rights(&["get"], "", &[&format!("r{n}")])));
        let bindings = many(61, &|n| {
            binding(&format!("b{n:02}"), ("Role", "viewer"), users.clone())
        });
        let roles = vec![role("Role", "viewer", rules)];
        let lists = [Some(bindings), Some(vec![]), Some(roles), Some(vec![])];
        let text = connect(lists).await.access().await.text;
        assert!(
            text.contains("to User u0, User u1, User u2, User u3, and 10 more gives Role viewer\n"),
            "{text}"
        );
        assert!(text.contains("\n  - (1 more, not listed)\n"), "{text}");
        assert!(text.ends_with("\n    - (3 more, not listed)"), "{text}");
        assert_eq!(text.matches("\n  - Role viewer\n").count(), 1);
    }

    #[test]
    fn names_the_rights_that_matter_most() {
        const IN_CLUSTER: Option<&str> = None;
        const HERE: Option<&str> = Some("argocd");
        let found = |rules: Vec<Value>, only_in| {
            let object = json!({ "rules": rules });
            let facts =
                wackops_kube::access::access_facts("rbac.authorization.k8s.io/v1", "Role", &object);
            match facts {
                Some(AccessFacts::Role(rules)) => powers(&rules, only_in).join("; "),
                other => panic!("{other:?}"),
            }
        };
        let change = "can change access rights";
        let act = "can act as somebody else";
        let start = "can start or change Pods";
        let hook = "can read and change what others send to the API server";
        for (verbs, api, resource, in_namespace, in_cluster) in [
            (["get"], "", "pods", "", ""),
            (["patch"], RBAC, "rolebindings", change, change),
            (["update"], RBAC, "roles", change, change),
            (["create"], RBAC, "clusterrolebindings", "", change),
            (["update"], RBAC, "clusterroles", "", change),
            (["impersonate"], "", "serviceaccounts", act, act),
            (["impersonate"], "", "users", "", act),
            (["impersonate"], "", "groups", "", act),
            (
                ["create"],
                "",
                "serviceaccounts/token",
                "can create tokens of ServiceAccounts",
                "can create tokens of ServiceAccounts",
            ),
            (
                ["list"],
                "",
                "secrets",
                "can read Secrets",
                "can read Secrets",
            ),
            (
                ["create"],
                "",
                "pods/exec",
                "can run commands in Pods",
                "can run commands in Pods",
            ),
            (
                ["get"],
                "",
                "pods/attach",
                "may run commands in Pods",
                "may run commands in Pods",
            ),
            (
                ["create"],
                "",
                "*/exec",
                "can run commands in Pods",
                "can run commands in Pods",
            ),
            (["create"], "apps", "deployments", start, start),
            (["patch"], "batch", "cronjobs", start, start),
            (["create"], "example.com", "deployments", "", ""),
            (
                ["patch"],
                "",
                "pods/ephemeralcontainers",
                "can run commands in Pods",
                "can run commands in Pods",
            ),
            (
                ["patch"],
                "admissionregistration.k8s.io",
                "mutatingwebhookconfigurations",
                "",
                hook,
            ),
            (
                ["create"],
                "admissionregistration.k8s.io",
                "validatingwebhookconfigurations",
                "",
                hook,
            ),
            (
                ["deletecollection"],
                "*",
                "*",
                "can delete objects of every kind",
                "can delete objects of every kind",
            ),
            (
                ["delete"],
                "",
                "namespaces",
                "can change or delete this namespace",
                "can change or delete namespaces",
            ),
            (["create"], "", "namespaces", "", ""),
            (
                ["update"],
                "certificates.k8s.io",
                "certificatesigningrequests/approval",
                "",
                "",
            ),
        ] {
            let rule = rights(&verbs, api, &[resource]);
            assert_eq!(found(vec![rule.clone()], HERE), in_namespace, "{resource}");
            assert_eq!(found(vec![rule], IN_CLUSTER), in_cluster, "{resource}");
        }
        let approve = || {
            let change = rights(
                &["update"],
                "certificates.k8s.io",
                &["certificatesigningrequests/approval"],
            );
            vec![
                change,
                rights(&["approve"], "certificates.k8s.io", &["signers"]),
            ]
        };
        assert_eq!(
            found(approve(), IN_CLUSTER),
            "can approve certificates, which can be logins"
        );
        assert_eq!(found(approve(), HERE), "");
        for (verb, resource, name, expected) in [
            ("create", "pods", "web", ""),
            ("patch", "pods", "web", start),
            ("create", "pods/exec", "web", "can run commands in Pods"),
            (
                "delete",
                "namespaces",
                "argocd",
                "can change or delete this namespace",
            ),
            ("delete", "namespaces", "other", ""),
        ] {
            let mut rule = rights(&[verb], "", &[resource]);
            rule["resourceNames"] = json!([name]);
            assert_eq!(
                found(vec![rule], HERE),
                expected,
                "{verb} {resource} {name}"
            );
        }
        let mut named = rights(&["get"], "", &["secrets"]);
        named["resourceNames"] = json!(["tls"]);
        assert_eq!(
            found(vec![named.clone()], HERE),
            "can read some Secrets by name"
        );
        let mut all_named = rights(&["*"], "*", &["*"]);
        all_named["resourceNames"] = json!(["tls"]);
        assert!(!found(vec![all_named], IN_CLUSTER).contains(EVERYTHING));
        let both = vec![named, rights(&["get"], "", &["*"])];
        assert!(found(both, HERE).starts_with("can read Secrets"));
        let all_of_core = found(vec![rights(&["*"], "", &["*"])], HERE);
        assert_eq!(all_of_core.split("; ").count(), 6, "{all_of_core}");
    }

    #[tokio::test]
    async fn a_question_can_include_the_access_rights() {
        let mut lists = some_lists();
        for (list, name, role, subjects) in [
            (
                1,
                "a",
                ("ClusterRole", "cluster-admin"),
                account("sec", "ext-authorization"),
            ),
            (
                1,
                "my-token",
                ("ClusterRole", "cluster-admin"),
                account("vault", "vault-token"),
            ),
            (
                0,
                "password",
                ("Role", "db-secret"),
                account("ci", "api-key"),
            ),
            (0, "b", ("Role", "authorization"), group("credentials")),
        ] {
            let bindings = lists[list].as_mut().unwrap();
            bindings.push(binding(name, role, subjects));
        }
        let roles = lists[2].as_mut().unwrap();
        for name in ["db-secret", "authorization"] {
            let secrets = rights(&["get"], "", &["secrets"]);
            roles.push(role("Role", name, json!([secrets])));
        }
        let text = connect(lists.clone()).await.access().await.text;
        let connected = connect(lists).await;
        connected
            .engine
            .save_ai_profile(ai_profile("http://127.0.0.1:11434/v1"))
            .await
            .unwrap();
        let mut settings = connected.engine.get_ai_settings();
        settings.enabled = true;
        connected.engine.save_ai_settings(settings).unwrap();
        let attachment = json!({ "kind": "namespaceAccess", "namespace": "argocd" });
        let request = PrepareAiPromptRequest {
            context_id: connected.context.clone(),
            generation: connected.generation,
            task_kind: AiTaskKind::AskQuestion,
            profile_id: None,
            user_prompt: "Who can do what?".into(),
            attachments: vec![serde_json::from_value(attachment).unwrap()],
            disabled_attachment_ids: Vec::new(),
            scrub_network_and_pii: None,
            max_context_tokens: None,
        };
        let prepared = connected.engine.prepare_ai_prompt(request).await.unwrap();
        // The redaction takes nothing out, also if a name ends like the one of a credential
        assert_eq!(prepared.attachments[0].redacted_preview, text);
        assert_eq!(
            prepared.attachments[0].label,
            "Access rights in namespace argocd"
        );
    }
}
