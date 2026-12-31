# ADR 0001: Architecture, Technology Stack, and Workspace Layout

- **Status:** Accepted
- **Date:** 2026-12-30
- **Owners:** Systems Architect, Kubernetes Platform and Security Lead
- **Product:** Ìṣàkóso (`Ìṣàkóso - Management / Operations`)
- **Identifiers:** ASCII project/crate id `isakoso`; provisional bundle id `app.isakoso.desktop`

## 1. Context and Handoff Reconciliation

This ADR reconciles the four engineering handoff documents (`beacon-review-notes.md`, `beacon-implementation-prompt.md`, `isakoso-rust-implementation-prompt.md`, and `isakoso-lead-agent-prompt.md`) into one binding architectural baseline for Ìṣàkóso.
Previous explorations produced two legacy prototype names (`Beacon` and `atupa`) and surfaced critical operational and UX defects during review.
Those review findings directly shape the architecture locked in this document and in [ADR 0002](./0002-state-security-and-kube-engine.md).

The reconciled product identity and non-negotiable constraints are locked as follows:

- **Canonical product naming:** The product name is `Ìṣàkóso`, and the full display title is `Ìṣàkóso - Management / Operations`.
  The ASCII repository, Cargo workspace, and executable identifier is `isakoso`.
  The provisional reverse-DNS desktop bundle identifier is `app.isakoso.desktop`.
  Legacy prototype names (`Beacon` and `atupa`) must never appear in UI copy, window titles, installers, bundle metadata, crate names, or user-facing documentation.
- **Target platform and packaging:** Ìṣàkóso targets Windows 11 and Windows 10 as a native desktop Kubernetes operations workbench.
  The release package is a Windows NSIS installer under 25 MB with zero bundled external CLI or runtime sidecars (no bundled `kubectl`, `helm`, Node.js, or JVM).
- **Resource and responsiveness budgets:** Idle working-set memory must stay under 200 MB on a typical connected cluster, and interactive fuzzy search across 10,000+ cached Kubernetes objects must remain responsive under 50 ms p95.
- **Accessibility and typography:** The interface must conform to WCAG 2.2 AA, work cleanly with Windows Narrator and keyboard-only navigation, and shape Unicode NFC Yoruba diacritics (`Ìṣàkóso`) accurately without glyph collisions.
- **Operational truthfulness and safety:** All Kubernetes reads, YAML inspection, logs, exec PTY, port-forwarding, Helm v3 decoding, and mutations run natively in Rust without shelling out to `kubectl` or `helm`.
  Every surface uses an explicit typed `RequestState`, defaults to read-only, isolates contexts strictly, and never leaks credentials to the UI or disk.

## 2. Decision: Technology Stack

We adopt **Rust + Tauri 2 + React / TypeScript / Vite (Windows WebView2)** as the application architecture for Ìṣàkóso.

All security-sensitive and systems-heavy subsystems live in compiled Rust workspace crates under `src-tauri/`.
The WebView2 frontend is a strictly unprivileged React/TypeScript presentation shell that communicates with Rust exclusively through typed Tauri 2 IPC commands and event streams.

### 2.1 Candidate Stack Evaluation

| Criterion | Rust + Tauri 2 + React/TS/Vite (Selected) | Pure Rust GUI (`gpui` / `iced` / `egui` / `slint`) | Electron (Chromium + Node.js) | .NET / WinUI 3 / Avalonia |
| --- | --- | --- | --- | --- |
| Windows NSIS installer size | `< 25 MB` (reuses inbox WebView2 runtime; target 10-18 MB) | `< 20 MB` (single static binary) | `80-150+ MB` (bundles full Chromium + Node.js) | `60-120 MB` self-contained (or requires .NET runtime) |
| Idle RAM footprint | `< 200 MB` total working set | `40-100 MB` | `300-600+ MB` typical baseline | `120-250 MB` |
| WCAG 2.2 AA and Windows Narrator (UIA) | First-class UIA tree via WebView2 semantic HTML5/ARIA, focus management, forced colors | Incomplete or experimental Windows UIA/Narrator support across complex tables and dialogs | First-class UIA tree via Chromium | Strong in WinUI 3; uneven in Avalonia for dense custom grids |
| Yoruba NFC shaping (`Ìṣàkóso`) | DirectWrite + HarfBuzz shaping with full system font fallback | Frequent diacritic/underdot alignment and fallback issues across toolkits | DirectWrite + HarfBuzz shaping | DirectWrite shaping (WinUI 3) or Skia/HarfBuzz (Avalonia) |
| Dense ops UI ecosystem (10k+ virtualized tables, semantic diff, PTY terminal, topology graph) | Mature React/TS libraries (`xterm.js`, virtualized grids, diff viewers, SVG/Canvas graphs) | Requires building complex grids, terminal emulators, and diff viewers largely from scratch | Mature React/TS libraries | Moderate ecosystem; weaker terminal/diff/graph parity |
| Rust-owned Kubernetes and security core | Native Rust `kube-rs`, `rustls`, `rusqlite`, zero FFI boundary to backend engine | Native Rust core | Requires Node N-API/FFI bridge or weaker JS Kubernetes/TLS stack | C# Kubernetes client ecosystem; loses Rust memory safety and single-stack engine |
| External CLI/runtime sidecars | Zero required sidecars | Zero required sidecars | Bundles Node.js runtime; often falls back to CLI spawning | Requires .NET runtime or large self-contained runtime |

### 2.2 Rationale for Rejecting Alternatives

- **Pure Rust GUI (`gpui`, `iced`, `egui`, `slint`):** Although pure Rust GUIs offer minimal memory overhead, they fail our Windows accessibility and shipping-quality bars for an operations workbench.
  Complex virtualized resource tables, keyboard-navigable master-detail inspectors, live ARIA status announcements for Windows Narrator, high-contrast mode, interactive PTY terminals, and accurate Yoruba NFC combining-mark shaping require years of toolkit maturity that WebView2 already provides natively on Windows 11 and Windows 10.
- **Electron:** Bundling Chromium and Node.js violates both the `< 25 MB` NSIS installer target and the `< 200 MB` idle RAM target.
  Electron also expands the JavaScript supply-chain attack surface and introduces an unnecessary IPC/FFI layer if the Kubernetes engine is written in Rust.
- **.NET / WinUI 3 / Avalonia:** WinUI 3 ties the UI tightly to Windows App SDK deployment overhead and moves the core Kubernetes engine away from Rust's `kube-rs` + `rustls` ecosystem.
  Avalonia adds Skia rendering complexity without matching WebView2's WCAG 2.2 AA and Narrator reliability for dense data tables and embedded terminals.

### 2.3 Security Boundary of the Chosen Stack

Tauri 2 enforces a clean process and capability separation between the Rust backend and the WebView2 UI.
The frontend runs with a strict Content Security Policy (no inline script execution, no remote script loading, no direct filesystem or shell plugin permissions).
Kubeconfig files, TLS certificates, bearer tokens, exec credential plugin outputs, and SQLite database handles exist exclusively inside the Rust process and never cross the IPC boundary.

## 3. Repository and Cargo Workspace Layout

The repository transitions from the initial stub crate into a two-layer desktop layout:

- **Repository root:** Frontend configuration (`package.json`, `tsconfig.json`, `vite.config.ts`), React/TypeScript source (`src/`), architecture docs (`docs/adr/`), and packaging assets.
- **Rust workspace (`src-tauri/`):** A Cargo workspace containing the thin Tauri 2 desktop binary crate (`src-tauri/Cargo.toml`) and six focused library crates under `src-tauri/crates/`.

```text
isakoso/
  docs/
    adr/
      0001-architecture-and-stack.md
      0002-state-security-and-kube-engine.md
  src/                                  # React + TypeScript + Vite UI (unprivileged presentation shell)
  src-tauri/
    Cargo.toml                          # Cargo workspace root + Tauri 2 desktop app crate
    tauri.conf.json                     # Bundle id app.isakoso.desktop, NSIS config, strict CSP
    src/                                # Thin Tauri IPC command/event adapters and window lifecycle
    crates/
      isakoso-domain/                   # Pure domain types and IPC DTO contracts (zero I/O)
      isakoso-kube/                     # Kubeconfig, kube-rs/rustls client, watches, logs, exec, port-forward, Helm v3, RBAC, mutations
      isakoso-engine/                   # Per-context actors, generation guards, batching, fuzzy search, Write Mode
      isakoso-storage/                  # Bundled SQLite (%APPDATA%\Isakoso) and non-sensitive cache metadata (%LOCALAPPDATA%\Isakoso)
      isakoso-graph/                    # Real typed dependency edges with provenance and evidence-based Incident Lens
      isakoso-diagnostics/              # Redacted rolling logs, environment checks, diagnostics zip exporter
```

### 3.1 Crate Responsibilities and Boundaries

1. **`crates/isakoso-domain`**
   - Pure, synchronous, I/O-free domain model crate with minimal dependencies (`serde`, `thiserror`, timestamp/UUID value types).
   - Owns all cross-layer types: `ContextId`, `Generation`, `NamespaceScope`, `RequestState` (`idle`, `loading`, `live`, `refreshing`, `stale`, `offline`, `unauthorized`, `not_found`, `error`), `ResourceRef`, `ResourceSummary`, `ActionPreview`, `SemanticDiffLine`, `RbacVerdict`, `ActivityEntry`, `HelmReleaseSummary`, `TypedEdge`, and `IncidentFinding`.
   - Owns scoped response and stream envelopes (`ScopedResponse<T>`, `StreamEnvelope<T>`) so every crate and IPC handler enforces context and generation tagging uniformly.
2. **`crates/isakoso-kube`**
   - Owns multi-file kubeconfig loading (`KUBECONFIG` semicolon-separated paths on Windows, falling back to `%USERPROFILE%\.kube\config`) and projects only safe context metadata (never exposing tokens, private keys, or passwords to the UI).
   - Builds `kube-rs` + `k8s-openapi` + `rustls` clients without OpenSSL or external `kubectl` invocation.
   - Implements API group and CRD discovery, paginated `LIST` and bookmark-aware `WATCH` with `resourceVersion` tracking and `410 Gone` relist plus jittered exponential backoff.
   - Implements native pod log streaming, interactive exec PTY streaming, loopback-bound local port-forwarding, Helm v3 Secret decoding (double base64 + gzip + JSON, distinguishing forbidden/error from 0 releases), `SelfSubjectAccessReview` RBAC checks, and server-side dry-run plus optimistic-concurrency mutations (`resourceVersion`).
3. **`crates/isakoso-engine`**
   - Owns per-context isolated engine actors keyed by `ContextId`, preventing cross-context state bleed.
   - Maintains monotonic `Generation` counters and strictly discards stale or previous-context responses before state commits or UI emission.
   - Coalesces high-frequency watch deltas and log chunks over bounded channels to protect UI frame pacing.
   - Maintains an in-memory fuzzy search index capable of sub-50 ms queries across 10,000+ cached objects per context.
   - Enforces read-only default and explicit context-scoped Write Mode that resets automatically to read-only on context switch.
4. **`crates/isakoso-storage`**
   - Owns embedded SQLite (`rusqlite` with `bundled` SQLite and WAL mode) in `%APPDATA%\Isakoso\isakoso.db` for user preferences, saved Projects, and redacted Session Activity audit entries.
   - Manages non-sensitive cache metadata in `%LOCALAPPDATA%\Isakoso`.
   - Enforces a strict storage boundary that never persists Kubernetes Secret values, kubeconfig credentials, bearer tokens, pod logs, or exec output.
5. **`crates/isakoso-graph`**
   - Computes deterministic `TypedEdge` relationships exclusively from verified Kubernetes object fields with explicit provenance (`ownerRef`, `scheduledOn`, `serviceSelector`, `ingressBackend`, `configRef`).
   - Runs the evidence-based Incident Lens (`IncidentFinding`), strictly separating active incidents from hygiene advice and never labeling workloads scheduled on a Node as "upstream callers".
6. **`crates/isakoso-diagnostics`**
   - Owns centralized secret redaction, redacted rolling log files under `%LOCALAPPDATA%\Isakoso\logs`, Windows/kube environment health checks, and the redacted diagnostics `.zip` exporter.
7. **Tauri Shell (`src-tauri/src/`)**
   - Registers Tauri 2 commands, streams events to the WebView2 window, configures native Windows window framing and lifecycle cleanup, and contains zero Kubernetes business logic.

### 3.2 Workspace Dependency Graph

The workspace dependency graph is strictly acyclic so unit tests for domain types, graph algorithms, storage migrations, and engine state transitions run fast without requiring a live Kubernetes cluster or WebView2 host.

```mermaid
flowchart TD
    UI["WebView2 React/TS UI (src/)"] --> SHELL["Tauri 2 Shell (src-tauri/src)"]
    SHELL --> ENGINE["isakoso-engine"]
    SHELL --> STORAGE["isakoso-storage"]
    SHELL --> DIAG["isakoso-diagnostics"]
    SHELL --> DOMAIN["isakoso-domain"]
    ENGINE --> DOMAIN
    ENGINE --> KUBE["isakoso-kube"]
    ENGINE --> GRAPH["isakoso-graph"]
    ENGINE --> STORAGE
    ENGINE --> DIAG
    KUBE --> DOMAIN
    KUBE --> DIAG
    GRAPH --> DOMAIN
    STORAGE --> DOMAIN
    STORAGE --> DIAG
    DIAG --> DOMAIN
```

## 4. IPC Contract Conventions

All Tauri commands and events adhere to three contract rules:

1. **Camel-case JSON serialization:** Wire DTOs in `isakoso-domain` serialize with `#[serde(rename_all = "camelCase")]` and tagged enums (`#[serde(tag = "kind", rename_all = "camelCase")]` or `snake_case` discriminant where explicitly defined for `RequestState`) so TypeScript discriminated unions map cleanly to Rust enums.
2. **Mandatory scope and generation tagging:** Every query command accepts `{ contextId, generation, scope }`, and every response or event payload carries `{ contextId, generation, scope, state }`.
3. **Explicit stream lifecycle:** Long-lived streams (watches, pod logs, exec PTY sessions, port-forward status) are created with a Rust-assigned `streamId` bound to `(ContextId, Generation)` and are cancelled deterministically when the operator switches context, changes scope, or closes the owning view.

## 5. Non-Functional Targets and Verification Gates

| Dimension | Target | Verification Gate |
| --- | --- | --- |
| Windows installer | `< 25 MB` NSIS `.exe` | Release CI measures NSIS artifact size and fails build over 25 MB |
| Idle memory | `< 200 MB` combined working set | Windows performance smoke test after 60 s idle on connected cluster |
| Search scalability | `< 50 ms` p95 across 10,000+ objects | Criterion / Rust unit benchmark in `isakoso-engine` |
| External binaries | Zero required `kubectl` or `helm` binaries | Integration test runs with stripped `PATH` (excluding `kubectl`/`helm`) |
| Accessibility | WCAG 2.2 AA + Windows Narrator | Automated axe checks plus manual Narrator and keyboard-only pass |
| Unicode NFC | Exact `Ìṣàkóso` rendering | Visual inspection on Windows 11/10 Segoe UI Variable and UI tests |

## 6. Consequences

### Positive

- Clear crate boundaries allow parallel development across backend platform, engine, graph, storage, frontend, and Windows release tracks without merge contention.
- Rust owns 100% of TLS, authentication, kubeconfig parsing, redaction, and mutation guards, eliminating browser-side credential exposure.
- Native WebView2 delivers Windows 11/10 accessibility, text shaping, and compact installer size without sacrificing React/TypeScript productivity.

### Tradeoffs and Mitigations

- **WebView2 runtime prerequisite on legacy Windows 10 hosts:** Windows 11 includes WebView2 inbox, while some minimal Windows 10 installations may lack it.
  The NSIS installer configuration will use Tauri's standard WebView2 evergreen bootstrapper check so missing runtimes are handled cleanly without bloating the installer.
- **Rust-to-TypeScript DTO drift risk:** Maintaining parallel Rust structs and TypeScript interfaces can drift over time.
  All wire types are centralized in `isakoso-domain` and checked by schema/serialization golden tests (with optional TypeScript type generation coordinated with the frontend lead).
- **Dynamic CRD typing complexity:** Arbitrary CustomResourceDefinitions do not have compile-time `k8s-openapi` structs.
  `isakoso-kube` handles CRDs via `kube::api::DynamicObject` and projects them into uniform `ResourceSummary` and structured inspection models inside `isakoso-domain`.
