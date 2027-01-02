//! Who can do what in a namespace.

use crate::ai_orchestrator::left_out;
use crate::{WackOpsEngine, is_current};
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
    /// `None` if the role is not known.
    powers: Option<Vec<&'static str>>,
}

impl Binding<'_> {
    /// Name and subjects.
    fn describe(&self) -> String {
        let mut names: Vec<String> = self.subjects.iter().map(subject).collect();
        let more = names.len().saturating_sub(MAX_SUBJECTS);
        names.truncate(MAX_SUBJECTS);
        if more > 0 {
            names.push(format!("and {more} more"));
        }
        format!("{} to {}", self.object.resource_ref.name, names.join(", "))
    }

    /// Kind and name of the role, with the rights that matter most.
    fn describe_role(&self) -> String {
        let (kind, name) = self.role;
        match self.powers.as_deref() {
            None => format!("{kind} {name} (not found, so its rights are unknown)"),
            Some([]) => format!("{kind} {name}"),
            Some(powers) => format!("{kind} {name} (notable: {})", powers.join(", ")),
        }
    }

    fn strength(&self) -> usize {
        match self.powers.as_deref() {
            Some([EVERYTHING]) => usize::MAX,
            // It can be anything
            None => usize::MAX - 1,
            Some(powers) => powers.len(),
        }
    }
}

fn access_text(namespace: &str, reads: [(&str, Read); 4]) -> AccessText {
    let mut lines = vec![
        format!("Access rights in namespace {namespace}, from RBAC"),
        "A RoleBinding gives rights only in this namespace, also if it names a ClusterRole, and none on cluster-wide resources such as nodes. A ClusterRoleBinding gives them in every namespace.".to_string(),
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
    let [bindings, cluster_bindings, roles, cluster_roles] =
        reads.map(|(_, read)| read.data.unwrap_or_default());

    let mut rules: BTreeMap<RoleKey, &[AccessRule]> = BTreeMap::new();
    for role in roles.iter().chain(&cluster_roles) {
        if let Some(AccessFacts::Role(found)) = &role.relations.access {
            rules.insert((&role.resource_ref.kind, &role.resource_ref.name), found);
        }
    }
    let read_bindings = |objects, in_cluster| {
        let mut found = bindings_of(objects, &rules, in_cluster);
        found.sort_by_key(|binding| Reverse(binding.strength()));
        found
    };
    let here = read_bindings(&bindings, false);
    let (own, everywhere): (Vec<_>, Vec<_>) = read_bindings(&cluster_bindings, true)
        .into_iter()
        .partition(is_of_kubernetes);
    let (strong, weak): (Vec<_>, Vec<_>) = everywhere.into_iter().partition(|b| b.strength() > 0);

    lines.push(format!(
        "RoleBindings, only in this namespace ({}):",
        here.len()
    ));
    for binding in here.iter().take(MAX_BINDINGS) {
        lines.push(format!(
            "  - RoleBinding {}: {}",
            binding.describe(),
            binding.describe_role()
        ));
    }
    lines.extend(left_out(here.len(), MAX_BINDINGS));

    lines.push(format!(
        "ClusterRoleBindings, in every namespace, with notable or unknown rights ({}), strongest first:",
        strong.len()
    ));
    for same_role in by_role(&strong[..strong.len().min(MAX_BINDINGS)]) {
        let given: Vec<String> = same_role.iter().map(|b| b.describe()).collect();
        lines.push(format!(
            "  - {}: {}",
            same_role[0].describe_role(),
            given.join("; ")
        ));
    }
    lines.extend(left_out(strong.len(), MAX_BINDINGS));
    if !weak.is_empty() {
        let given: Vec<String> = weak
            .iter()
            .take(MAX_BINDINGS)
            .map(Binding::describe)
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
        lines.push(format!("  - {} {}:", role.0, role.1));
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
    rules: &BTreeMap<RoleKey<'a>, &[AccessRule]>,
    in_cluster: bool,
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
                    powers: rules.get(&role).map(|rules| powers(rules, in_cluster)),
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

/// Whether it is one of the bindings that Kubernetes makes in every cluster, and nobody gave it to
/// more than its own parts.
fn is_of_kubernetes(binding: &Binding) -> bool {
    let object = binding.object;
    let label = object.labels.get("kubernetes.io/bootstrapping");
    let is_default = label.is_some_and(|value| value == "rbac-defaults");
    let is_harmless = binding.powers.as_ref().is_some_and(Vec::is_empty);
    object.resource_ref.name.starts_with("system:")
        && is_default
        && binding.subjects.iter().all(|subject| match &*subject.kind {
            "ServiceAccount" => subject.namespace.as_deref() == Some("kube-system"),
            _ => {
                subject.name.starts_with("system:")
                    && (is_harmless || group_meaning(&subject.name).is_none())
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
            format!("every ServiceAccount of namespace {namespace}")
        }
    })
}

fn subject(subject: &AccessSubject) -> String {
    let AccessSubject {
        kind,
        name,
        namespace,
    } = subject;
    match (kind.as_str(), namespace) {
        ("ServiceAccount", Some(namespace)) => format!("ServiceAccount {namespace}/{name}"),
        ("Group", _) => match group_meaning(name) {
            Some(meaning) => format!("Group {name} ({meaning})"),
            None => format!("Group {name}"),
        },
        _ => format!("{kind} {name}"),
    }
}

fn rule(rule: &AccessRule) -> String {
    let verbs = rule.verbs.join(", ");
    if !rule.urls.is_empty() {
        return format!("{verbs} on the URLs {}", rule.urls.join(", "));
    }
    let groups: Vec<&str> = rule
        .groups
        .iter()
        .map(|group| if group.is_empty() { "core" } else { group })
        .collect();
    let only = match rule.names.is_empty() {
        true => String::new(),
        false => format!(", only those named {}", rule.names.join(", ")),
    };
    format!(
        "{verbs} on {} ({}){only}",
        rule.resources.join(", "),
        groups.join(", ")
    )
}

const EVERYTHING: &str = "can do everything";

/// Rights that matter most for security, in plain words. A RoleBinding gives none on resources
/// that belong to no namespace.
fn powers(rules: &[AccessRule], in_cluster: bool) -> Vec<&'static str> {
    const WRITE: &[&str] = &["create", "update", "patch"];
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
        rules.iter().any(|rule| rule.allows(verbs, group, resource))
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
    let changes_bindings = allowed(WRITE, RBAC, "rolebindings")
        || (in_cluster && allowed(WRITE, RBAC, "clusterrolebindings"));
    let changes_roles =
        allowed(WRITE, RBAC, "roles") || (in_cluster && allowed(WRITE, RBAC, "clusterroles"));
    let acts_as = |who| allowed(&["impersonate"], "", who);
    let secrets: &[&str] = &["get", "list", "watch"];
    let shells = |verbs| {
        let mut ways = ["pods/exec", "pods/attach"].iter();
        ways.any(|way| allowed(verbs, "", way))
    };
    [
        (
            changes_bindings || changes_roles,
            "can change access rights",
        ),
        (
            acts_as("serviceaccounts") || (in_cluster && (acts_as("users") || acts_as("groups"))),
            "can act as somebody else",
        ),
        (
            allowed(&["create"], "", "serviceaccounts/token"),
            "can create tokens of ServiceAccounts",
        ),
        (unnamed(secrets, "", "secrets"), "can read Secrets"),
        (
            !unnamed(secrets, "", "secrets") && allowed(secrets, "", "secrets"),
            "can read some Secrets by name",
        ),
        (shells(&["create"]), "can run commands in Pods"),
        (
            // Older versions of Kubernetes allow it with this right too
            !shells(&["create"]) && shells(&["get"]),
            "may run commands in Pods",
        ),
        (
            in_cluster && allowed(&["create", "get"], "", "nodes/proxy"),
            "can reach every Pod through the kubelet of its node",
        ),
        (
            WORKLOADS
                .iter()
                .any(|(group, kind)| allowed(WRITE, group, kind)),
            "can start or change Pods",
        ),
    ]
    .into_iter()
    .filter_map(|(has, text)| has.then_some(text))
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
                    "system:basic",
                    ("ClusterRole", "basic"),
                    group("system:authenticated"),
                )),
                of_kubernetes(binding(
                    "system:controller",
                    ("ClusterRole", "ops"),
                    account("kube-system", "controller"),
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
                role("ClusterRole", "ops", json!([secrets, nodes])),
            ]),
        ]
    }

    #[tokio::test]
    async fn tells_who_can_do_what_in_a_namespace() {
        let AccessText { text, refs } = connect(some_lists()).await.access().await;
        let lines: Vec<&str> = text.lines().skip(4).collect();
        assert_eq!(
            lines,
            [
                "RoleBindings, only in this namespace (4):",
                "  - RoleBinding lost to Group devs: Role gone (not found, so its rights are unknown)",
                "  - RoleBinding deployers to Group devs, User anna: ClusterRole ops (notable: can read Secrets)",
                "  - RoleBinding viewers to ServiceAccount ci/bot: Role viewer",
                "  - RoleBinding without to ServiceAccount ci/bot: Role empty",
                "ClusterRoleBindings, in every namespace, with notable or unknown rights (5), strongest first:",
                "  - ClusterRole cluster-admin (notable: can do everything): cluster-admin to Group system:masters (administrators, RBAC does not limit them)",
                "  - ClusterRole ops (notable: can read Secrets, can reach every Pod through the kubelet of its node): metrics to ServiceAccount monitoring/agent; system:moved to ServiceAccount ci/bot; system:opened to Group system:authenticated (everybody who is logged in, and every ServiceAccount); system:stolen to User mallory",
                "ClusterRoleBindings, in every namespace, without notable rights (1): system:own to ServiceAccount kube-system/other",
                "Not listed: 2 default bindings of Kubernetes for its own parts (system:...)",
                "Rules of these roles:",
                "  - ClusterRole ops:",
                "    - get on secrets (core)",
                "    - get on nodes/proxy (core)",
                "  - Role viewer:",
                "    - get, list on pods (core), only those named web",
                "  - Role empty:",
                "    - none",
                "  - ClusterRole cluster-admin:",
                "    - * on * (*)",
                "  - ClusterRole basic:",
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
        let unknown = "deployers to Group devs, User anna: ClusterRole ops (not found, so its rights are unknown)";
        assert!(text.contains(unknown), "{text}");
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
        assert!(text.contains("viewers to ServiceAccount ci/bot"), "{text}");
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
        assert!(text.contains("u11, and 2 more: Role viewer\n"), "{text}");
        assert!(text.contains("\n  - (1 more, not listed)\n"), "{text}");
        assert!(text.ends_with("\n    - (3 more, not listed)"), "{text}");
        assert_eq!(text.matches("\n  - Role viewer:\n").count(), 1);
    }

    #[test]
    fn names_the_rights_that_matter_most() {
        const IN_CLUSTER: bool = true;
        let found = |rules: Vec<Value>, in_cluster| {
            let object = json!({ "rules": rules });
            let facts =
                wackops_kube::access::access_facts("rbac.authorization.k8s.io/v1", "Role", &object);
            match facts {
                Some(AccessFacts::Role(rules)) => powers(&rules, in_cluster).join("; "),
                other => panic!("{other:?}"),
            }
        };
        let change = "can change access rights";
        let act = "can act as somebody else";
        let start = "can start or change Pods";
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
        ] {
            let rule = rights(&verbs, api, &[resource]);
            assert_eq!(found(vec![rule.clone()], false), in_namespace, "{resource}");
            assert_eq!(found(vec![rule], IN_CLUSTER), in_cluster, "{resource}");
        }
        let mut named = rights(&["get"], "", &["secrets"]);
        named["resourceNames"] = json!(["tls"]);
        assert_eq!(
            found(vec![named.clone()], false),
            "can read some Secrets by name"
        );
        let mut all_named = rights(&["*"], "*", &["*"]);
        all_named["resourceNames"] = json!(["tls"]);
        assert!(!found(vec![all_named], IN_CLUSTER).contains(EVERYTHING));
        let both = vec![named, rights(&["get"], "", &["*"])];
        assert!(found(both, false).starts_with("can read Secrets"));
        let all_of_core = found(vec![rights(&["*"], "", &["*"])], false);
        assert_eq!(all_of_core.split("; ").count(), 5, "{all_of_core}");
    }

    #[tokio::test]
    async fn a_question_can_include_the_access_rights() {
        let connected = connect(some_lists()).await;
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
        };
        let prepared = connected.engine.prepare_ai_prompt(request).await.unwrap();
        let prepared = serde_json::to_string(&prepared).unwrap();
        assert!(
            prepared.contains("Access rights in namespace argocd"),
            "{prepared}"
        );
        assert!(
            prepared.contains("RoleBinding deployers to Group devs, User anna: ClusterRole ops"),
            "{prepared}"
        );
    }
}
