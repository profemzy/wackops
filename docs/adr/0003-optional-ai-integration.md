# ADR 0003: Optional OpenAI-Compatible AI Integration

- **Status:** Accepted
- **Date:** 2026-12-31
- **Owners:** Systems Architect, DevOps/SRE Lead, Security Lead, UI/UX Lead
- **Amended:** 2026-12-31, for macOS and Linux (section 3.2)
- **Product:** Ìṣàkóso (`Ìṣàkóso - Management / Operations`)
- **Related:** [ADR 0001: Architecture, Technology Stack, and Workspace Layout](./0001-architecture-and-stack.md), [ADR 0002: State Truthfulness, Security Model, and Kubernetes Engine Semantics](./0002-state-security-and-kube-engine.md)

## 1. Context and Product Premise

Operators troubleshooting live Kubernetes clusters frequently jump across five or more surfaces to correlate container termination states, previous crash logs, Warning events, dependency blast radius, RBAC `403` denials, opaque CRD specs, and Helm revision deltas.
While `Ìṣàkóso` solves deterministic cluster visibility and guarded writes natively in Rust, an optional, user-supplied OpenAI-compatible LLM integration can materially reduce triage time when designed as a **bounded, cited SRE co-processor**.

At the same time, careless AI integrations routinely break desktop Kubernetes tools through ungrounded hallucinations, silent data exfiltration, prompt injection from untrusted pod logs, bloated installer binaries, and noisy chatbot chrome.
This ADR locks the architecture, security boundaries, Rust crate design, and UI/UX contracts for optional AI integration through Phase 2 delivery while strictly preserving all invariants in ADR 0001 and ADR 0002.

### Locked Product Decisions

1. **Default is no AI (strict opt-in):** On a fresh installation or whenever AI is unconfigured/disabled, `Ìṣàkóso` makes zero AI network calls, allocates zero AI HTTP clients or background tasks, and renders zero AI chrome across navigation, toolbar, Home, tables, or the Resource Inspector.
   Opting in means the operator explicitly configures an OpenAI-compatible endpoint and credentials (either local/private such as Ollama, LiteLLM, vLLM, or llama.cpp, or cloud such as OpenAI or OpenRouter) and enables AI in Settings.
2. **Delivery scope (Phase 0 + Phase 1 + Phase 2):** Implementation ships security/diff prerequisites (Phase 0), the grounded read-only triage core (Phase 1: Incident Lens RCA and Pod Log Triage), and safe draft-remediation & day-2 operational workflows (Phase 2: YAML/CRD Explainer + Draft Remediation Handoff, RBAC `403` / `Can I?` Minimal Policy Diagnosis, Dependency Map Blast-Radius Analysis, and Helm Revision Diff & Upgrade Risk Analysis).
   Natural-language filter translation, shift-handoff Markdown export, and primary-plus-fallback endpoint routing remain scoped for a future Phase 3.
3. **Deterministic Rust remains authoritative:** AI never owns cluster counts, health badges, `RequestState`, dependency edges, incident detection, redaction, or cluster mutation execution.
   AI has zero ability to invoke mutations, exec commands, reveal Secrets, or toggle Write Mode.

## 2. Crate Architecture and Acyclic Dependency Graph

We introduce a dedicated Rust library crate `src-tauri/crates/isakoso-ai` under the Cargo workspace (`src-tauri/Cargo.toml`, Edition 2024).
`isakoso-domain` remains strictly I/O-free (`serde`, `chrono`, `uuid`).
`isakoso-ai` depends **only** on `isakoso-domain` and `isakoso-diagnostics`, with zero dependency on `isakoso-kube`, `isakoso-storage`, `isakoso-graph`, or `isakoso-engine`.

```mermaid
flowchart TD
    UI["WebView2 React/TS UI (src/)"] --> SHELL["Tauri 2 Shell (src-tauri/src)"]
    SHELL --> ENGINE["isakoso-engine"]
    ENGINE --> DOMAIN["isakoso-domain"]
    ENGINE --> KUBE["isakoso-kube"]
    ENGINE --> GRAPH["isakoso-graph"]
    ENGINE --> STORAGE["isakoso-storage"]
    ENGINE --> DIAG["isakoso-diagnostics"]
    ENGINE --> AI["isakoso-ai"]
    AI --> DOMAIN
    AI --> DIAG
    KUBE --> DOMAIN
    KUBE --> DIAG
    GRAPH --> DOMAIN
    STORAGE --> DOMAIN
    STORAGE --> DIAG
    DIAG --> DOMAIN
```

### Module Responsibilities in `crates/isakoso-ai`

- `lib.rs`: Public `AiProvider` and `SecretStore` traits, typed `AiError`, endpoint classification (`Loopback`, `PrivateNetwork`, `PublicCloud`), and base URL normalization.
- `client.rs`: `OpenAiCompatProvider` built on `reqwest 0.13` (`rustls-no-provider` + `ring` + `rustls-platform-verifier`), DNS-pinned SSRF checks, disabled auto-redirects, and custom CA PEM loading.
- `sse.rs`: Hand-written (~150 LOC) bounded WHATWG SSE parser supporting split UTF-8 frames, `:` heartbeat comments, `choices[0].delta.content` (`reasoning_content` is skipped), mid-stream JSON error payloads, Ollama EOF without `[DONE]`, non-SSE JSON fallback, and hard caps (256 KiB per event frame, 16 MiB total streamed body).
- `credentials.rs`: `WindowsCredentialStore` using `windows-sys 0.61` (`Win32_Security_Credentials`: `CredWriteW`, `CredReadW`, `CredDeleteW`, `CredFree`) plus `InMemorySecretStore` for tests.
- `context.rs`: Deterministic, redacted, token-budgeted context packer, nonce-delimited untrusted telemetry framing, and post-generation citation verifier.
- `capabilities.rs`: In-memory per-`(profile_id, model)` compatibility cache for `stream_options`, `max_tokens` vs `max_completion_tokens`, and 3-tier structured-output fallback (`json_schema` -> `json_object` -> fenced Markdown sections).

### Dependency and Size Budget Discipline

Because `src-tauri/Cargo.lock` already includes `reqwest 0.13.6`, `rustls 0.23.49`, `ring 0.17.14`, `rustls-platform-verifier 0.7.1`, `hyper 1.13.1`, `url 2.5.9`, `secrecy 0.10.3`, `zeroize 1.9.2`, and `windows-sys 0.61.2`:

- `reqwest` MUST use `default-features = false` with `features = ["rustls-no-provider", "http2", "system-proxy", "stream", "json", "gzip"]` and explicit `rustls::crypto::ring::default_provider().install_default()` once at startup.
- Do NOT enable `reqwest 0.13`'s default `rustls` feature (which pulls `aws-lc-rs`), do NOT enable `native-tls`/OpenSSL, and do NOT bundle `tiktoken-rs` or, on Windows and macOS, `keyring` (see the amendment in section 3.2).
- Token estimation uses conservative deterministic sizing (`ceil(bytes / 3.5) + framing` with a 10% safety reserve).
- The Windows NSIS installer MUST remain strictly under 25 MB, and idle memory with AI disabled MUST remain under 200 MB with zero startup overhead.

## 3. Transport, Endpoint Compatibility, and Credential Boundaries

### 3.1 Strict Rust-Only Egress and Tauri CSP

- `src-tauri/tauri.conf.json` keeps `connect-src ipc: http://ipc.localhost https://ipc.localhost;`, `img-src 'self' asset: https://asset.localhost data: blob:;`, and `withGlobalTauri: false` unchanged.
- `src-tauri/capabilities/default.json` adds zero HTTP, filesystem, shell, or opener plugins.
- All outbound LLM requests execute strictly inside Rust.

### 3.2 Windows Credential Manager Storage

**Amendment for macOS and Linux:** the rules below describe Windows.
On macOS, keys are stored in Keychain through `security-framework`, which `rustls-platform-verifier` already brings in.
On Linux, they are stored in the Secret Service (GNOME Keyring, KWallet) through `keyring`.
Without a usable key store, saving a key fails: there is no fallback to a file or to memory.
The other rules apply on every system: no key in the database, no command that reads a key back to the UI, and the same size and character limits.

- User API keys are stored exclusively in Windows Credential Manager via `CredWriteW` (`CRED_TYPE_GENERIC`, `CRED_PERSIST_LOCAL_MACHINE`, target `app.isakoso.desktop/ai-profile/{profile_id}`, max `2048` UTF-8 bytes, rejecting `\r`/`\n`/`\0`).
- An RAII guard scrubs OS-allocated credential blob bytes with `write_bytes(..., 0, len)` before calling `CredFree`.
- Retrieved keys live inside a non-`Serialize`, redacted-`Debug` `ApiKeySecret(Zeroizing<String>)` newtype and are marked `HeaderValue::set_sensitive(true)` before dropping immediately after request construction.
- `%APPDATA%\Isakoso\isakoso.db` (`ai_profiles` table) has **no `api_key` column**.
- No IPC command may ever read back a raw API key to WebView2; `AiProviderProfile` exposes only `has_api_key: bool`, optional `key_last4: Option<String>` (only when key length `>= 16`), and `key_updated_at`.
- Auth modes support `Bearer`, `ApiKeyHeader { header_name }`, and `None` (local Ollama / llama.cpp / LAN vLLM).

### 3.3 TLS, SSRF, Redirect, and Timeout Controls

- **TLS verification:** Uses `rustls-platform-verifier` (Windows Trusted Root CAs) plus optional per-profile PEM `ca_cert_path` (`tls_certs_merge`), TLS 1.2+ minimum.
  **`danger_accept_invalid_certs(true)` is strictly forbidden.**
- **Endpoint classification and scheme policy:**
  - `Loopback` (`127.0.0.0/8`, `::1`): `https://` and `http://` permitted; `.no_proxy()` forced so loopback traffic is never misrouted to corporate proxies.
  - `PrivateNetwork` (RFC1918, Tailscale/CGNAT `100.64.0.0/10`, IPv6 ULA `fc00::/7`): `https://` required by default; plaintext `http://` requires explicit per-profile `allow_insecure_lan_http: true` and renders a persistent warning badge.
  - `PublicCloud`: `https://` strictly mandatory with zero override.
- **SSRF & DNS rebinding defense:** Resolve DNS in Rust prior to connect, canonicalize every `IpAddr` (`to_canonical()`), unconditionally block link-local / cloud IMDS (`169.254.0.0/16`, `fe80::/10`, `fd00:ec2::254`, `100.100.100.200`), unspecified/multicast/broadcast ranges, active `Ìṣàkóso` loopback port-forwards, and the active cluster's API server host+port; classify across all resolved IPs using the highest-risk tier; pin validated `SocketAddr`s via `resolve_to_addrs`.
- **Redirect policy:** `reqwest::redirect::Policy::none()` so `Authorization` headers and cluster telemetry are never forwarded across HTTP 30x redirects.
- **Split timeouts and retries:** `connect_timeout` (10s), `first_byte_timeout` (30s default, configurable up to 180s for cold local GPU loads), `stream_idle_timeout` (45s, reset on SSE `:` heartbeats), and `total_timeout` (600s, so that a slow local model can use its whole output limit).
  Retry at most twice before the first token on `429` (honoring `Retry-After` up to 15s unless quota-exhausted) or `502`/`503`/`504`; never retry `400`/`401`/`403`/`404`/`422` or cancellation.
- **Base URL normalization:** Append `/v1` only when path is empty or `/`; preserve explicit paths (`/v1`, `/api/v1`, `/v1beta/openai`); strip accidental trailing `/chat/completions` or `/models`; reject embedded credentials, query strings, or fragments.

## 4. Pre-Egress Redaction, Two-Phase Egress, and Prompt-Injection Safety

### 4.1 Hard Data-Exclusion Invariants

The following data MUST NEVER enter an AI prompt or staging buffer:
- Kubernetes `Secret` `data` and `stringData` (only `MaskedSecretKey` metadata - key names and byte lengths - may be referenced).
- UI-revealed Secret values (`reveal_secret`).
- Kubeconfig auth material and Windows user home paths (`ContextInfo.source_path`).
- `metadata.managedFields` and `metadata.annotations["kubectl.kubernetes.io/last-applied-configuration"]` on ALL resource kinds.
- ConfigMap `binaryData` (replaced with `<BINARY_DATA_OMITTED: N bytes>`).
- Raw Helm v3 release Secrets and any `Secret`/`SecretList` documents inside Helm manifests (parsed structurally via `serde_yaml_ng`, replacing the fragile line-substring check in `isakoso-kube/src/helm.rs`).
- Pod Exec PTY transcripts.

### 4.2 Strengthened Pre-Egress Redactor (`isakoso-diagnostics`)

Extend `isakoso-diagnostics` before shipping AI egress to close existing blind spots and return `RedactionOutcome { sanitized, stats }`:
- Propagate secret-kind context recursively into nested JSON maps.
- Redact Kubernetes container `env` entries (`{"name": "<SENSITIVE_NAME>", "value": "..."}`) and sensitive CLI flag pairs in `command`/`args`.
- Fix `URL_CREDS_RE` to catch password-only URLs (`redis://:pass@host:6379`) plus SAS/signature query parameters and JDBC/ADO.NET semicolon connection strings.
- Detect standalone 3-segment JWTs (`eyJ...`), high-confidence vendor token prefixes (`AKIA`/`ASIA`, `AIza`, `ya29.`, `ghp_`/`github_pat_`, `glpat-`, `sk-`/`sk-proj-`/`sk-ant-`/`sk_live_`, `hf_`, `xox[baprs]-`, `tskey-`, `hvs.`/`hvb.`, `npm_`, `pypi-`), additional auth headers (`Cookie`, `Set-Cookie`, `X-Api-Key`, `X-Vault-Token`, `Private-Token`), quoted passwords with spaces, YAML block scalars, `.dockerconfigjson` auth blocks, PGP/PuTTY private keys, ConfigMap `.env` key-values, and allowlist-guarded high-entropy blobs (preserving UUIDs and `sha256:` image digests).
- Provide a deterministic privacy pseudonymizer (`scrub_network_and_pii`, on by default) replacing internal IPs, private hostnames, emails, and user names in paths (`[IP_1]`, `[HOST_1]`, `[EMAIL_1]`, `/home/[USER_1]/...`).
  A placeholder keeps its meaning in a conversation.
  The app fills the real values in on the user's computer, before it reads drafts and citations from an answer, and sends placeholders back to the AI.

### 4.3 Two-Phase Egress Protocol and Per-Context Egress Control

1. **`prepare_ai_prompt`:** Rust validates `(ContextId, Generation)` and the context's egress policy, fetches/reads referenced objects in Rust, runs hard exclusions + multi-pass redaction on both cluster attachments and `userPrompt`, enforces `max_context_bytes` (default 64 KiB, hard cap 128 KiB), wraps untrusted telemetry in a per-request 128-bit random nonce (`<untrusted_k8s_telemetry_<nonce> ...>`), strips invisible Unicode Tag characters (`U+E0000..=U+E007F`), BiDi overrides (`U+202A..=U+202E`, `U+2066..=U+2069`, `U+200E`, `U+200F`), ANSI escapes, and NUL bytes, caches the immutable payload by `manifest_id` (5-minute TTL, purged on context switch), and returns `PreparedPromptManifest` with exact redacted preview text and `RedactionStats`.
2. **`send_ai_prompt`:** Consumes `manifest_id`, re-verifies `(ContextId, Generation)` and policy, streams coalesced `AiStreamEnvelope` deltas (`40ms` / `256` bytes) over Tauri `Channel`, and cancels deterministically on `select_context()`, `set_namespace_scope()`, drawer close, user Stop, or `shutdown()`.
3. **Per-context egress behavior once user opts into AI:**
   - Default confirmation mode is **`Ask`** (operator reviews the Context Manifest showing destination `Local / Private` vs `External Cloud`, attachments, token estimate, and redaction count before clicking `Send to <host>`).
   - Every context supports explicit **`Allow`**, **`Ask`**, or **`Block`** overrides in Settings (`ai_context_policies` table in SQLite v2).
   - Contexts whose name/cluster matches production heuristics (`prod`, `prd`, `live`) display an explicit persistent egress banner when sending to a `PublicCloud` endpoint and default to `Ask` with `scrub_network_and_pii` recommended.

### 4.4 Prompt-Injection, Safe Draft Remediation, and Safe Markdown Rendering

- Outbound chat requests MUST NEVER include `tools`, `functions`, or `tool_choice`; response deserializers ignore any injected tool calls.
- Any AI-proposed YAML, ConfigMap edit, or scale change is tagged `Source: AI Draft` and handed off strictly into `YamlViewer` or `MutationPreviewDialog` (`preview_mutation` -> Write Mode -> `SelfSubjectAccessReview` -> server-side dry-run -> real field-level `SemanticDiffLine[]` -> explicit human confirmation).
- **Mandatory prerequisite in `isakoso-kube/src/client.rs`:** Upgrade `ApplyYaml` / `CreateYaml` preview to reject multi-document `---` smuggling, enforce exact `apiVersion`/`kind`/`metadata.name`/`metadata.namespace` identity match against `req.target`, compute real field-level JSON/YAML diffs, run a static K8s Security Risk Linter (`privileged`, `allowPrivilegeEscalation`, `runAsUser: 0`, dangerous capabilities, `hostNetwork`/`hostPID`/`hostIPC`, `hostPath`, image/command changes, RBAC/webhook/Secret edits -> surfacing `security_warnings` and forcing typed resource-name confirmation), and bind `execute_action` to a Rust-verified `preview_id` hash.
- AI-proposed diagnostic exec commands may only pre-fill `TerminalPane` with `confirmedExec = false` and NEVER auto-run.
- AI-proposed `Delete` drafts are forbidden.
- When GitOps/Helm ownership labels or annotations (`argocd.argoproj.io/*`, `fluxcd.io/*`, `meta.helm.sh/release-name`, `objectset.rio.cattle.io/id`) are detected, draft cards warn of live drift and promote **"Copy GitOps Patch"** as primary.
- React renders AI output via a strict AST allowlist (`p`, `h1`-`h4`, `ul`, `ol`, `li`, `pre`, `code`, `blockquote`, `strong`, `em`, `del`, `table`, `hr`, `br`) with zero `dangerouslySetInnerHTML`, zero `<img>`/`<svg>`/`<iframe>`, inert non-clickable links (preventing `javascript:`, `file://`, and Windows SMB `\\host\share` NTLM leaks), and stripped BiDi/Tag characters.

## 5. Storage and Auditability (`PRAGMA user_version = 2`)

- `isakoso.db` (`%APPDATA%\Isakoso\isakoso.db`) migrates from `user_version = 1` to `2` adding `ai_profiles` (non-secret metadata only) and `ai_context_policies`, storing `AiSettings` in `preferences` under `key = 'ai_settings'`.
- `session_activity` records metadata-only AI entries (`kind = "AiAssistant"`, profile/model, endpoint host/class, resource kind and name, context policy, pseudonymization, attachment types, context size, redaction count, duration, how the answer ended, token usage, citation count, outcome, correlation ID) and NEVER stores prompts, cluster excerpts, or responses.
- Active chat messages, staged manifests, and drafts stay strictly in volatile RAM and clear on context switch or app exit.
- `DiagnosticsStore::export_zip` scrubs `%USERPROFILE%` paths and includes only sanitized AI profile counts/classes and redacted lifecycle logs.

## 6. UI/UX, Visual Identity, and Windows UIA Accessibility

- **Distinct semantic identity:** Because `Sparkles` and Violet (`--isakoso-hygiene-*`) are claimed by Advisory Hygiene and Demo Sandbox, AI uses `BrainCircuit` (`lucide-react`), a dedicated **Petrol Cyan** token family (`--isakoso-ai-*` meeting WCAG 2.2 AA/AAA in Light and Obsidian Crimson Dark), and a **3px dashed left border** (preserving solid-truth vs dashed-hypothesis distinction in Windows `forced-colors`).
- **Zero 3rd-column clutter (`120-130%` zoom safe):** When `selectedResource !== null`, `ResourceInspector` exposes a conditional trailing `AI` tab (plus a `Split with Evidence` 55/45 toggle in Focus Mode `Ctrl+Shift+M` at `>= 1080px`).
  Contextual triggers appear strictly when AI is ready in `IncidentLensView`, `ResourceInspector` (`Overview`, `Logs` Row 2, `YAML` non-Secret, `Events`), `RbacView` (denied checks), `DependencyMapView` (unhealthy node blast radius), and `HelmView` (revision diff).
- **Grounded clickable citations:** Verified `[Log L<seq>]`, `[YAML <path>]`, `[Event: <Reason>]`, and `[<Kind>/<name>]` chips jump directly to the target tab/line/resource with a `.ai-citation-highlight` indicator and a pinned `Back to AI Analysis` breadcrumb restoring keyboard focus.
- **Narrator-safe `aria-live` and keyboard shortcuts:** NEVER attach `aria-live` to the streaming text container; announce only discrete lifecycle transitions (`started`, `still generating` at most every 12s, `stopped`, `complete`) via a single polite status region.
  Use `Ctrl+Shift+A` (toggle AI), `Ctrl+Enter` (confirm/send), and layered `Esc` (stop active stream first, preserving partial output before closing pane on second `Esc`).

## 7. Consequences and Verification Gates

- Every security, redaction, SSRF, redirect, Credential Manager, SQLite v1->v2 migration, mock OpenAI SSE streaming, citation-verification, mutation-preview, and React Markdown XSS invariant MUST have automated tests in `cargo test --workspace` and `pnpm test`.
- Live verification MUST be performed via `windows-cua` in both Dark and Light themes at `120-130%` zoom, confirming zero UI change when AI is unconfigured and full E2E streaming, citation jump, Context Manifest preview, and safe draft handoff when opted in.
