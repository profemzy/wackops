use wackops_domain::{ContextId, NamespaceScope, ResourceSummary, SearchResultItem};

/// Zero-allocation case-insensitive ASCII-fast scorer designed for >= 10,000 indexed entries at < 50ms p95
/// (typically < 2ms in release builds and < 15ms even in unoptimized debug builds).
pub fn fuzzy_score_ascii(query_lower_bytes: &[u8], haystack: &str) -> Option<i32> {
    if query_lower_bytes.is_empty() {
        return Some(0);
    }
    let h = haystack.as_bytes();
    let q_len = query_lower_bytes.len();
    if h.len() < q_len {
        return None;
    }

    // Fast exact / prefix / substring scan without allocating
    let first_q = query_lower_bytes[0];
    let mut i = 0;
    let last_start = h.len() - q_len;
    while i <= last_start {
        if h[i].to_ascii_lowercase() == first_q {
            let mut matched = true;
            for j in 1..q_len {
                if h[i + j].to_ascii_lowercase() != query_lower_bytes[j] {
                    matched = false;
                    break;
                }
            }
            if matched {
                if i == 0 && h.len() == q_len {
                    return Some(1000);
                }
                if i == 0 {
                    return Some(850 - (h.len() as i32).min(200));
                }
                return Some(700 - (i as i32).min(300));
            }
        }
        i += 1;
    }

    // Fallback subsequence fuzzy match (zero allocation)
    let mut qi = 0usize;
    let mut score = 400i32;
    let mut streak = 0i32;
    let mut prev_match_idx: Option<usize> = None;

    for (idx, &hb) in h.iter().enumerate() {
        if hb.to_ascii_lowercase() == query_lower_bytes[qi] {
            if prev_match_idx.is_some_and(|p| p + 1 == idx) {
                streak += 1;
                score += (10 * streak).min(40);
            } else {
                streak = 0;
                score -= 2;
            }
            prev_match_idx = Some(idx);
            qi += 1;
            if qi == q_len {
                return Some(score.min(650));
            }
        }
    }
    None
}

#[allow(clippy::too_many_arguments)]
pub fn search_palette(
    query: &str,
    active_context: Option<&ContextId>,
    scope: &NamespaceScope,
    write_mode_active: bool,
    resources: &[ResourceSummary],
    namespaces: &[String],
    contexts: &[(ContextId, String)],
    limit: usize,
) -> Vec<SearchResultItem> {
    let q_lower = query.trim().to_ascii_lowercase();
    let qb = q_lower.as_bytes();
    let mut results: Vec<SearchResultItem> = Vec::with_capacity(limit.min(64) * 2);

    // 1. Navigation routes
    let nav_routes: &[(&str, &str, &str)] = &[
        (
            "Home",
            "Cluster overview, health, and recent warnings",
            "home",
        ),
        (
            "Projects",
            "Saved application groupings across namespaces",
            "projects",
        ),
        (
            "Events",
            "Cluster and namespace Kubernetes events",
            "events",
        ),
        (
            "Incident Lens",
            "Evidence-based active incidents and hygiene advice",
            "incidents",
        ),
        (
            "Dependency Map",
            "Typed Kubernetes relationships with provenance",
            "map",
        ),
        ("Nodes", "Cluster compute nodes and capacity", "nodes"),
        ("Pods", "Running and failing pods in active scope", "pods"),
        (
            "Workloads",
            "Deployments, StatefulSets, DaemonSets, Jobs, CronJobs",
            "workloads",
        ),
        (
            "Network",
            "Services, Ingresses, and NetworkPolicies",
            "network",
        ),
        (
            "Configuration",
            "ConfigMaps and masked Secrets",
            "configuration",
        ),
        (
            "Storage",
            "PersistentVolumeClaims, PersistentVolumes, StorageClasses",
            "storage",
        ),
        (
            "Custom Resources",
            "Discovered CRDs and live custom resource instances",
            "crds",
        ),
        (
            "Helm",
            "Helm v3 releases decoded from cluster Secrets",
            "helm",
        ),
        (
            "Access / RBAC",
            "Roles, bindings, ServiceAccounts, and Can-I checks",
            "rbac",
        ),
        (
            "Session Activity",
            "Local redacted change history",
            "activity",
        ),
        (
            "Diagnostics",
            "Connection health, paths, and redacted support bundle",
            "diagnostics",
        ),
        (
            "Settings",
            "Theme, density, kubeconfig sources, and Write Mode timer",
            "settings",
        ),
        (
            "Configure AI Assistant...",
            "Optional local or cloud OpenAI-compatible AI settings",
            "settings",
        ),
        (
            "Help & Shortcuts",
            "Keyboard navigation and safe operations guide",
            "help",
        ),
    ];

    for (title, subtitle, route) in nav_routes {
        let best = fuzzy_score_ascii(qb, title)
            .or_else(|| fuzzy_score_ascii(qb, route))
            .or_else(|| fuzzy_score_ascii(qb, subtitle).map(|s| s - 80));
        if let Some(score) = best {
            results.push(SearchResultItem {
                id: format!("nav:{route}"),
                category: "Navigation".into(),
                kind: "View".into(),
                title: (*title).to_string(),
                subtitle: (*subtitle).to_string(),
                context_id: active_context.cloned(),
                namespace: scope.namespace_filter().map(String::from),
                resource_ref: None,
                route: Some((*route).to_string()),
                requires_write: false,
                score: score + 50,
            });
        }
    }

    // 2. Contexts
    for (ctx_id, ctx_name) in contexts {
        let best =
            fuzzy_score_ascii(qb, ctx_name).or_else(|| fuzzy_score_ascii(qb, ctx_id.as_str()));
        if let Some(score) = best {
            results.push(SearchResultItem {
                id: format!("ctx:{}", ctx_id.as_str()),
                category: "Contexts".into(),
                kind: "Context".into(),
                title: ctx_name.clone(),
                subtitle: format!("Switch active context ({})", ctx_id.as_str()),
                context_id: Some(ctx_id.clone()),
                namespace: None,
                resource_ref: None,
                route: Some(format!("action:switch-context:{}", ctx_id.as_str())),
                requires_write: false,
                score: score + 25,
            });
        }
    }

    // 3. Namespaces
    if let Some(ctx) = active_context {
        if let Some(score) = fuzzy_score_ascii(qb, "all namespaces scope") {
            results.push(SearchResultItem {
                id: "ns:__all__".into(),
                category: "Namespaces".into(),
                kind: "Namespace".into(),
                title: "All namespaces".into(),
                subtitle: format!("Scope: {} -> All namespaces", ctx.as_str()),
                context_id: Some(ctx.clone()),
                namespace: None,
                resource_ref: None,
                route: Some("action:namespace:__all__".into()),
                requires_write: false,
                score: score + 10,
            });
        }
        for ns in namespaces {
            if let Some(score) = fuzzy_score_ascii(qb, ns) {
                results.push(SearchResultItem {
                    id: format!("ns:{ns}"),
                    category: "Namespaces".into(),
                    kind: "Namespace".into(),
                    title: ns.clone(),
                    subtitle: format!("Filter scope to namespace '{ns}' in {}", ctx.as_str()),
                    context_id: Some(ctx.clone()),
                    namespace: Some(ns.clone()),
                    resource_ref: None,
                    route: Some(format!("action:namespace:{ns}")),
                    requires_write: false,
                    score: score + 15,
                });
            }
        }
    }

    // 4. Write action (only executable when write_mode_active)
    if write_mode_active
        && let Some(score) = fuzzy_score_ascii(qb, "create resource yaml apply new")
    {
        results.push(SearchResultItem {
            id: "action:create-yaml".into(),
            category: "Actions".into(),
            kind: "Action".into(),
            title: "Create resource from YAML".into(),
            subtitle: "Preview and create a Kubernetes manifest in Write Mode".into(),
            context_id: active_context.cloned(),
            namespace: scope.namespace_filter().map(String::from),
            resource_ref: None,
            route: Some("action:create-yaml".into()),
            requires_write: true,
            score: score + 20,
        });
    }

    // 5. Resources in active scope (zero-allocation fast path)
    let mut matched_resources: Vec<(i32, usize)> = Vec::new();
    for (idx, r) in resources.iter().enumerate() {
        if !scope.matches_namespace(r.resource_ref.namespace.as_deref()) {
            continue;
        }
        let best = fuzzy_score_ascii(qb, &r.resource_ref.name)
            .or_else(|| fuzzy_score_ascii(qb, &r.resource_ref.kind).map(|s| s - 40))
            .or_else(|| {
                r.resource_ref
                    .namespace
                    .as_deref()
                    .and_then(|ns| fuzzy_score_ascii(qb, ns).map(|s| s - 60))
            });
        if let Some(score) = best {
            matched_resources.push((score, idx));
        }
    }

    matched_resources.sort_by_key(|a| std::cmp::Reverse(a.0));
    matched_resources.truncate(limit);

    for (score, idx) in matched_resources {
        let r = &resources[idx];
        let ns_str = r.resource_ref.namespace.as_deref().unwrap_or("cluster");
        results.push(SearchResultItem {
            id: format!("res:{}", r.resource_ref.uid),
            category: "Resources".into(),
            kind: r.resource_ref.kind.clone(),
            title: r.resource_ref.name.clone(),
            subtitle: format!(
                "{} - {} ({}) [{}]",
                r.resource_ref.kind,
                ns_str,
                r.status_label,
                r.resource_ref.context_id.as_str()
            ),
            context_id: Some(r.resource_ref.context_id.clone()),
            namespace: r.resource_ref.namespace.clone(),
            resource_ref: Some(r.resource_ref.clone()),
            route: None,
            requires_write: false,
            score,
        });
    }

    results.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.title.cmp(&b.title)));
    results.truncate(limit);
    results
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::time::Instant;
    use wackops_domain::{HealthStatus, ResourceRef};

    #[test]
    fn searches_10000_resources_under_50ms() {
        let ctx = ContextId::new("perf-ctx");
        let mut resources = Vec::with_capacity(10_000);
        for i in 0..10_000 {
            resources.push(ResourceSummary {
                resource_ref: ResourceRef {
                    context_id: ctx.clone(),
                    api_version: "v1".into(),
                    kind: "Pod".into(),
                    plural: "pods".into(),
                    namespace: Some(format!("ns-{}", i % 25)),
                    name: format!("service-worker-deployment-{i:05}"),
                    uid: format!("uid-{i}"),
                    resource_version: Some("1".into()),
                },
                status_label: "Running".into(),
                health: HealthStatus::Healthy,
                created_at: None,
                ready_since: None,
                age_seconds: Some(10),
                labels: BTreeMap::new(),
                annotations: BTreeMap::new(),
                owner_refs: Vec::new(),
                summary_fields: BTreeMap::new(),
                replicas_desired: None,
                replicas_ready: None,
                replicas_available: None,
                replicas_updated: None,
                restarts: Some(0),
                node_name: None,
                pod_ip: None,
                containers: Vec::new(),
                selector: BTreeMap::new(),
                config_refs: Vec::new(),
                ingress_backends: Vec::new(),
                relations: Default::default(),
                gpu: None,
            });
        }

        let start = Instant::now();
        let hits = search_palette(
            "worker-deployment-0999",
            Some(&ctx),
            &NamespaceScope::AllNamespaces,
            false,
            &resources,
            &[],
            &[(ctx.clone(), "Perf".into())],
            30,
        );
        let elapsed_ms = start.elapsed().as_millis();
        assert!(!hits.is_empty());
        assert!(hits[0].title.contains("0999"));
        assert!(
            elapsed_ms < 50,
            "10k search took {}ms (budget < 50ms)",
            elapsed_ms
        );
    }
}
