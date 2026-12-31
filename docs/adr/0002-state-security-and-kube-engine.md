# ADR 0002: State Truthfulness, Security Model, and Kubernetes Engine Semantics

- **Status:** Accepted
- **Date:** 2026-12-30
- **Owners:** Systems Architect, Kubernetes Platform and Security Lead
- **Related:** [ADR 0001: Architecture, Technology Stack, and Workspace Layout](./0001-architecture-and-stack.md)

## 1. Context and Core Invariants

Kubernetes operations tools fail operators catastrophically when they hide API errors behind empty green screens, mix data across clusters after a rapid context switch, allow accidental production mutations, or leak credentials into logs and disk caches.
This ADR locks the behavioral contracts for `isakoso-domain`, `isakoso-kube`, `isakoso-engine`, `isakoso-storage`, `isakoso-graph`, and `isakoso-diagnostics`.

Four invariants apply across every crate and UI surface without exception:

1. **Truth over optimism:** Every query, list, detail panel, badge count, and discovery call carries an explicit typed `RequestState`.
   A failed, timed-out, offline, or forbidden request must never coerce into `0`, an empty healthy list, or a green status indicator.
2. **Strict context and scope isolation:** Every engine actor, watch stream, cache entry, IPC request, and UI update is bound to `(ContextId, Generation, NamespaceScope)`.
   Stale or previous-context payloads are dropped unconditionally.
3. **Default read-only with guarded mutations:** Every context starts read-only and resets to read-only on context switch.
   Mutations require explicit Write Mode enabled in Rust, RBAC preflight (`SelfSubjectAccessReview`), a structured diff preview (`ActionPreview` + `SemanticDiffLine`), server-side dry-run where supported, explicit confirmation, optimistic concurrency (`resourceVersion`), and a redacted Session Activity audit entry.
4. **Zero credential leakage:** Secrets, bearer tokens, client private keys, kubeconfig auth payloads, pod logs, and exec PTY transcripts are never persisted to disk caches, never exposed to the UI by default, and always scrubbed before logging or exporting diagnostics.

## 2. Typed RequestState State Machine

All data surfaces in `isakoso-domain` model request lifecycle with the exact nine-variant `RequestState` enum:

| Variant | Wire Value | Meaning | Allowed UI Rendering |
| --- | --- | --- | --- |
| `Idle` | `idle` | No request initiated for this `(ContextId, NamespaceScope)` | Neutral placeholder; never show `0` count |
| `Loading` | `loading` | Initial fetch in flight with no prior snapshot | Skeleton or spinner; never show `0` count |
| `Live` | `live` | Authoritative snapshot loaded and watch stream healthy (if watched) | Authoritative rows and exact count (including legitimate `0`) |
| `Refreshing` | `refreshing` | Explicit refresh or watch relist in flight while keeping prior snapshot | Show last snapshot with active refresh indicator |
| `Stale` | `stale` | Prior snapshot retained, but watch or refresh failed beyond grace window | Show last snapshot with prominent stale badge, timestamp, and retry action |
| `Offline` | `offline` | API server unreachable (DNS, TCP, TLS, timeout, or proxy failure) | Explicit offline banner with redacted cause and reconnect control |
| `Unauthorized` | `unauthorized` | HTTP `401 Unauthorized` or `403 Forbidden` | Explicit auth-expired or RBAC-denied state with missing verb/resource details |
| `NotFound` | `not_found` | HTTP `404 Not Found` (missing resource, namespace, or CRD/API group) | Explicit not-found state; never show empty healthy table |
| `Error` | `error` | Unexpected HTTP 5xx, decode failure, or internal error | Explicit typed error state with correlation id and retry control |

```mermaid
stateDiagram-v2
    [*] --> idle
    idle --> loading : initial_fetch
    loading --> live : snapshot_ok
    loading --> unauthorized : http_401_or_403
    loading --> offline : transport_or_dns_fail
    loading --> not_found : http_404
    loading --> error : decode_or_5xx

    live --> refreshing : manual_refresh_or_410_relist
    live --> stale : watch_dropped_after_grace
    live --> unauthorized : watch_401_or_403
    live --> offline : watch_transport_fail

    refreshing --> live : relist_ok
    refreshing --> stale : relist_transient_fail
    refreshing --> unauthorized : http_401_or_403
    refreshing --> offline : transport_fail
    refreshing --> error : decode_or_5xx

    stale --> refreshing : backoff_retry_or_manual_refresh
    offline --> loading : reconnect_without_snapshot
    offline --> refreshing : reconnect_with_snapshot
    unauthorized --> loading : reauth_or_retry
    not_found --> loading : manual_retry
    error --> loading : manual_retry
```

### 2.1 Truthfulness Rules for Counts and Special Views

- **Summary counters and navigation badges:** Counters display a numeric value only when `RequestState` is `live`, or when `refreshing`/`stale` carries a clearly marked last-known count alongside a stale/refresh indicator.
  In `idle`, `loading`, `offline`, `unauthorized`, `not_found`, or `error`, badges display a state glyph or dash rather than `0`.
- **Helm v3 releases:** Listing Helm releases reads `v1/Secret` objects with label `owner=helm` and type `helm.sh/release.v1`.
  If the API server returns `403 Forbidden`, the Helm view transitions to `unauthorized` and explains that Secret list permissions are required rather than showing `0 releases`.
  If individual release Secrets fail base64, gzip, or JSON decoding, valid releases render alongside an explicit partial-decode warning rather than silently disappearing.

## 3. Context Isolation, Actor Engine, and Generation Guards (`isakoso-engine`)

### 3.1 Identity and Scoping Primitives

- **`ContextId`:** Deterministic, collision-resistant identifier derived from normalized kubeconfig source identity and context name (never a mutable list index).
- **`NamespaceScope`:** Explicit enum distinguishing `AllNamespaces`, `Single(String)`, and `ClusterScoped`.
- **`Generation`:** Strictly monotonic `u64` counter managed by `isakoso-engine` and incremented on every context switch, namespace scope change, or forced reload.

### 3.2 Per-Context Isolated Actors

Each active `ContextId` owns a dedicated Tokio actor (`ContextActor`) with strictly private state:

- Dedicated `kube::Client` instance and API/CRD discovery cache.
- Per-GVK in-memory object store and watch supervisor handles.
- Per-context in-memory fuzzy search index.
- Active log stream, exec PTY session, and port-forward tunnel registries.
- Context-local Write Mode state (`write_enabled: bool`, expiry timestamp, confirmation audit state).

When the operator switches from context `A` to context `B`:

1. `isakoso-engine` increments the active `Generation` and immediately resets Write Mode on context `A` to read-only (`write_enabled = false`).
2. Foreground watch emitters and active log streams bound to the superseded generation are cancelled so no further UI frames are emitted for context `A`.
3. Idle background actors exceeding the configured eviction TTL are torn down cleanly to keep idle working-set memory under 200 MB.
4. Both the Rust dispatcher and the React/TypeScript store validate `(contextId, generation)` on every incoming response and event, silently dropping any mismatched payload.

### 3.3 Coalesced Batching and Fuzzy Search Index

- **Watch coalescing:** Raw Kubernetes watch events (`Applied`, `Deleted`, `Restarted`) update the actor's authoritative in-memory store immediately, while UI delta notifications are coalesced over a bounded interval (100-250 ms) or batch-size threshold so high-churn clusters do not saturate WebView2 IPC.
- **Log batching:** Pod log streams write into bounded line batches with explicit client backpressure, pause/follow semantics, and dropped-line counters if a container emits extreme log volume.
- **Fuzzy search over 10,000+ objects:** Each `ContextActor` maintains an incremental in-memory fuzzy search index over `ResourceSummary` fields (kind, apiVersion, namespace, name, status, labels, owner/node metadata).
  Index updates happen incrementally on coalesced watch deltas, targeting sub-50 ms p95 interactive search latency at 10,000+ objects without blocking watch ingestion.

## 4. Kubernetes Platform Semantics (`isakoso-kube`)

`isakoso-kube` implements all Kubernetes operations natively in Rust via `kube-rs`, `k8s-openapi`, and `rustls`, with zero `kubectl` or `helm` CLI invocation.

### 4.1 Multi-File Kubeconfig Loading and Credential Boundaries

- Discovery honors the `KUBECONFIG` environment variable (split on Windows `;` separators, ignoring empty segments, preserving standard Kubernetes first-definition-wins merge precedence across contexts, clusters, and users) and defaults to `%USERPROFILE%\.kube\config` when `KUBECONFIG` is unset.
- Operators may register additional kubeconfig file paths in preferences, where only file paths are stored and kubeconfig contents are never copied into app storage.
- Kubeconfig projection to the UI includes only safe metadata: `ContextId`, context name, cluster name, API server URL, default namespace, auth mechanism classification (`client-cert`, `bearer-token`, `exec-plugin`, `oidc`, `basic`, `unknown`), TLS verification flag (`insecureSkipTlsVerify`), and source file path.
- Raw bearer tokens, passwords, client certificate private keys, and raw kubeconfig YAML are never serialized across IPC.
- Standard Kubernetes `exec` credential plugins (`client.authentication.k8s.io/v1` and `v1beta1`) are invoked directly via `std::process::Command` without shell mediation (`cmd.exe` or PowerShell are never spawned), with strict timeouts and in-memory-only token handling.
- TLS uses `rustls` exclusively (no OpenSSL dependency on Windows).
  If a kubeconfig cluster specifies `insecure-skip-tls-verify: true`, `isakoso-kube` honors the operator's kubeconfig setting while flagging `insecureTls: true` so the UI displays a persistent security warning badge.

### 4.2 API Discovery, Watches, and `410 Gone` Recovery

- **Discovery:** On context activation, `isakoso-kube` discovers core `v1` resources, aggregated API groups, and CustomResourceDefinitions, caching `ApiResource` descriptors in memory.
  Discovery failures in one optional aggregated API group degrade only that group rather than failing the entire cluster connection.
- **List and Watch protocol:**
  1. Execute paginated `LIST` (with `limit` chunking) to build the initial snapshot and capture `metadata.resourceVersion`.
  2. Start `WATCH` from that `resourceVersion` with `allowWatchBookmarks=true` so quiet namespaces advance their bookmark version cleanly.
  3. On HTTP `410 Gone` (resourceVersion expired due to etcd compaction), transition the collection to `refreshing`, perform a full clean relist, compute exact additions/updates/deletions against the prior snapshot, and resume watching from the new `resourceVersion`.
  4. On transient transport or 5xx errors, apply exponential backoff with full jitter (500 ms base up to 30 s cap), transition to `stale` (or `offline` when unreachable), and expose next-retry timing plus a manual reconnect trigger.

### 4.3 Logs, Exec PTY, Port-Forward, and Helm v3 Decoding

- **Pod logs:** Native Kubernetes pod log API supporting `follow`, `tailLines`, `sinceSeconds`, `timestamps`, `previous`, and container/init-container selection.
- **Exec PTY:** Native Kubernetes pod exec channel supporting terminal resize (`channel 4`), stdin/stdout/stderr framing, explicit session teardown on tab close or context switch, and zero disk persistence of terminal output.
- **Port-forward:** Native Kubernetes pod port-forward bound strictly to `127.0.0.1` loopback by default (never binding `0.0.0.0`), tracked in the owning `ContextActor`, and automatically closed when the operator disconnects the context or exits Ìṣàkóso.
- **Helm v3 Secrets:** Decode `v1/Secret` objects matching `owner=helm` and `type=helm.sh/release.v1` natively in Rust:
  1. Kubernetes API `data.release` bytes (base64-decoded from Secret JSON payload).
  2. Helm v3 storage-driver base64 decode.
  3. Gzip decompress when the gzip magic header (`0x1f 0x8b`) is present.
  4. Parse JSON release payload into `HelmReleaseSummary` (`name`, `namespace`, `revision`, `status`, `chartName`, `chartVersion`, `appVersion`, `updatedAt`, `description`) without exposing unredacted Secret values from rendered manifests.

## 5. Mutation Safety, RBAC Preflight, and Write Mode

All mutations follow a mandatory five-stage pipeline enforced in Rust:

1. **Context-scoped Write Mode gate:** Every mutating command first checks `actor.is_write_enabled()` in Rust.
   Write Mode defaults to `false`, applies only to a single `ContextId`, supports a configurable auto-lock timer (default 15 minutes), and resets immediately to `false` on context switch or application restart.
2. **RBAC preflight (`SelfSubjectAccessReview`):** Before previewing or executing a mutation, `isakoso-kube` queries `authorization.k8s.io/v1` `SelfSubjectAccessReview` to produce `RbacVerdict` (`Allowed`, `Denied { reason }`, or `Unknown { error }`).
   Verdicts are cached briefly per `(ContextId, NamespaceScope, verb, group, resource, subresource)` and invalidated on auth refresh.
3. **Structured diff and dry-run (`ActionPreview`):** `isakoso-kube` constructs an `ActionPreview` containing the target `ResourceRef`, `RbacVerdict`, ordered `SemanticDiffLine` entries (path-aware added, removed, modified, and context lines), and the result of a Kubernetes server-side dry-run (`dryRun=All`) wherever supported.
   Admission webhook rejections and schema errors are surfaced directly in the preview before confirmation.
4. **Optimistic concurrency and confirmation:** Updates and patches send `metadata.resourceVersion` (or Server-Side Apply with explicit field manager `isakoso` when appropriate) so concurrent cluster edits return HTTP `409 Conflict` and prompt a clean reload and re-diff instead of silent overwrite.
   Destructive actions (`delete`, node `drain`, scale-to-zero) require explicit typed confirmation of the target resource name.
5. **Redacted audit trail (`ActivityEntry`):** Every attempted mutation (succeeded, conflicted, denied, or failed) writes a redacted `ActivityEntry` into `%APPDATA%\Isakoso\isakoso.db` recording timestamp, `ContextId`, `NamespaceScope`, action verb, target `ResourceRef`, dry-run outcome, final outcome, and redacted diff summary.

### 5.1 Secret Viewing and Redaction Rules

- Kubernetes `Secret` `data` fields are masked by default when inspecting a Secret.
- Revealing an individual key value requires an explicit per-key operator action, remains strictly in volatile UI memory, and re-masks automatically on navigation or context switch.
- A shared redaction module in `isakoso-diagnostics` scrubs bearer tokens, `Authorization` / `Proxy-Authorization` headers, PEM private keys, kubeconfig credentials (`token`, `client-key-data`, `password`), Kubernetes `Secret` `data`/`stringData` maps, and sensitive key/value patterns (`*SECRET*`, `*TOKEN*`, `*PASSWORD*`, `*API_KEY*`, database URLs with embedded credentials) before writing any log entry, `ActivityEntry`, or diagnostics archive.

## 6. Storage Architecture (`isakoso-storage`)

`isakoso-storage` uses `rusqlite` with the `bundled` feature (statically linked SQLite, WAL journal mode, foreign keys enabled, forward-only migrations via `PRAGMA user_version`) across two standard Windows directories:

- **`%APPDATA%\Isakoso\isakoso.db` (persistent user state):**
  - `preferences`: theme, density, default namespace behavior, Write Mode auto-lock timeout, and user-added kubeconfig file paths.
  - `projects`: operator-defined logical workspaces grouping contexts, namespaces, and pinned resource views.
  - `session_activity`: redacted `ActivityEntry` audit history with bounded retention and JSON/CSV export.
- **`%LOCALAPPDATA%\Isakoso\` (machine-local ephemeral state):**
  - `logs/`: redacted rolling application logs managed by `isakoso-diagnostics`.
  - `cache/`: optional non-sensitive metadata (for example last-seen cluster labels and UI layout state).

**Hard storage prohibition:** `isakoso-storage` must never persist Kubernetes Secret values, kubeconfig credentials or tokens, raw pod logs, exec PTY output, or unredacted cluster object payloads to SQLite or any file on disk.

## 7. Typed Dependency Graph and Incident Lens (`isakoso-graph`)

### 7.1 Real Typed Edges with Provenance (`TypedEdge`)

Every relationship edge in `isakoso-graph` is derived deterministically from observed Kubernetes object fields and carries explicit `EdgeProvenance`:

| `EdgeKind` | Direction (`source -> target`) | Exact Provenance Field |
| --- | --- | --- |
| `ownerRef` | Child -> Controller (e.g., `Pod -> ReplicaSet -> Deployment`) | `metadata.ownerReferences[].uid` |
| `scheduledOn` | `Pod -> Node` | `spec.nodeName` |
| `serviceSelector` | `Service -> Pod` | `Service.spec.selector` matched to `Pod.metadata.labels` (corroborated by `EndpointSlice.endpoints[].targetRef` when available) |
| `ingressBackend` | `Ingress -> Service` | `Ingress.spec.rules[].http.paths[].backend.service.name` and `spec.defaultBackend` |
| `configRef` | `Pod -> ConfigMap / Secret / PVC / ServiceAccount` | `spec.volumes[]`, `spec.containers[].envFrom[]`, `spec.containers[].env[].valueFrom`, `spec.serviceAccountName` |

- **No fabricated edges:** `isakoso-graph` never invents heuristic or name-prefix edges without backing Kubernetes references.
- **Accurate Node terminology:** Pods linked to a Node via `scheduledOn` represent workloads hosted by that Node (`Hosted Pods` or `Scheduled Workloads`).
  Node dependants must never be labeled `upstream callers`.

### 7.2 Evidence-Based Incident Lens (`IncidentFinding`)

`IncidentFinding` strictly partitions findings into two disjoint categories:

1. **Active Incidents (`category = Incident`, severity `Critical` or `Warning`):** Backed by concrete runtime failure evidence such as `CrashLoopBackOff`, `ImagePullBackOff`, `OOMKilled`, `FailedScheduling`, `Node` `Ready=False` / `MemoryPressure` / `DiskPressure`, `Deployment` unavailable replicas, `Service` with zero ready endpoints in `EndpointSlice`, or recent `Warning` Kubernetes Events.
2. **Hygiene Advice (`category = Hygiene`, severity `Info`):** Configuration posture suggestions such as missing CPU/memory requests or limits, single-replica Deployments without a `PodDisruptionBudget`, mutable `:latest` tags, or privileged containers.

Hygiene findings are rendered in a clearly separate section and never inflate active incident counts or failure badges.
Every `IncidentFinding` attaches structured `evidence` records citing the exact `ResourceRef`, condition or event field, observed message, and timestamp.

## 8. Diagnostics and Privacy (`isakoso-diagnostics`)

- **Rolling logs:** Size-bounded and file-count-bounded structured logs written to `%LOCALAPPDATA%\Isakoso\logs`, passed through the central secret redactor before emission.
- **Environment checks:** Non-invasive local health report capturing Windows version, WebView2 runtime version, Ìṣàkóso build version, kubeconfig file existence/readability (paths redacted or anonymized on export, never file contents), and proxy environment variable presence (names only, never proxy passwords).
- **Diagnostics `.zip` exporter:** Bundles redacted rolling logs, environment check output, and optional anonymized engine metrics counters into a single `.zip` archive after running a final redaction verification pass over every archive entry.
