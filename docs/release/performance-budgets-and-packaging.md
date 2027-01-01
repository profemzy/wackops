# Performance Budgets, Security, and Windows Packaging Specification

## 1. Purpose and Scope

This document defines the performance budgets, measurement harness design, Tauri 2 security boundaries, Windows 11 desktop integration standards, NSIS per-user installer configuration, WebView2 distribution strategy, and code-signing policy for WackOps - Kubernetes & AI Operations.
Every release candidate targeting `x86_64-pc-windows-msvc` must satisfy the hard gates in this specification before publication.
All specifications in this document apply to `0.1.0` and subsequent minor releases unless superseded by an updated Architecture Decision Record.

## 2. Reference Workstation and Toolchain Baseline

All quantitative budgets are anchored to release builds measured on the reference Windows 11 workstation under AC power with no interactive debugger attached.

| Component | Baseline Specification |
| --- | --- |
| CPU | 12th Gen Intel Core i7-12850HX |
| Memory | 31.6 GB RAM |
| Operating System | Microsoft Windows 11 Pro (Build 26300) |
| WebView Runtime | Microsoft Edge WebView2 159.0.4402.78 |
| Rust Toolchain | Rust 1.101.0 (`x86_64-pc-windows-msvc`) |
| Node.js | 26.15.1 |
| Package Manager | pnpm 12.29.0 |
| Native Build Tools | Visual Studio 2022 MSVC |

Measurements taken on slower or faster hardware must record the host specification alongside the raw output so regressions can be normalized cleanly.
Debug builds are never eligible for budget sign-off because unoptimized Rust symbols, React development checks, and Vite HMR distort launch time, memory, and frame pacing.

## 3. Performance Budgets

The table below defines the release-blocking performance budgets for WackOps.

| Category | Metric | Budget Target | Gate Type | Primary Owner |
| --- | --- | --- | --- | --- |
| Startup | Cold launch to interactive first paint | <= 2.0 s | Hard | Rust + WebView2 |
| Startup | Warm launch to interactive first paint | <= 1.0 s | Hard | Rust + WebView2 |
| Responsiveness | Main-thread interaction feedback | Next frame (<= 16.67 ms at 60 Hz) | Hard | Frontend |
| Responsiveness | Main-thread Long Tasks during interaction | 0 tasks > 50 ms | Hard | Frontend |
| Data Grid | Virtualized table scrolling (10,000 rows) | 60 fps sustained | Hard | Frontend |
| Data Grid | Virtualized table sort and filter (10,000 rows) | p95 < 100 ms | Hard | Rust / Frontend |
| Search | Command palette query-to-render (10,000 entries) | p95 < 50 ms | Hard | Rust / Frontend |
| Streaming Logs | Ingestion throughput | >= 5,000 lines/s | Hard | Rust + IPC |
| Streaming Logs | UI flush cadence | <= 20 batches/s | Hard | Rust + Frontend |
| Streaming Logs | Log viewer buffer capacity | Bounded 20,000-line ring buffer | Hard | Frontend / Rust |
| Topology Map | Pan and zoom (2,000 nodes, 5,000 typed edges) | 60 fps sustained | Hard | Canvas / Worker |
| Topology Map | Graph layout execution | 100% off main thread | Hard | Worker / Rust |
| Memory | Idle private working set (full process tree) | <= 200 MB | Hard | Rust + WebView2 |
| Memory | Private working set after loading 5,000 resources | <= 350 MB | Hard | Rust + WebView2 |
| CPU | Idle CPU utilization (60 s average) | <= 1.0% | Hard | Rust + WebView2 |
| Packaging | Base NSIS installer (`WackOps-Setup-0.1.0-x64.exe`) | <= 25 MB (26,214,400 bytes) | Hard | Release Packaging |

## 4. Measurement Methodology and Harness Design

Every performance budget requires a deterministic, repeatable benchmark harness that emits structured JSON telemetry (`perf-report.json`) with environment metadata, Git commit SHA, sample distributions (`p50`, `p95`, `p99`, `max`), and explicit `PASS` or `FAIL` verdicts.

### 4.1 Startup Timing (Cold and Warm Launch)

Startup latency is measured from native OS process entry to the first interactive frame rendered inside WebView2.

1. Record a monotonic high-resolution timestamp (`std::time::Instant` / `QueryPerformanceCounter`) as the first operation in Rust `main()`.
2. Defer non-critical background discovery (provider polling, telemetry hydration, secondary caches) until after the initial shell paints.
3. Expose the Rust start offset over a minimal startup IPC command or window initialization payload.
4. On the frontend, fire a completion marker inside the first `requestAnimationFrame` callback after the application shell mounts and input handlers attach.
5. Cold launch protocol: point `WEBVIEW2_USER_DATA_FOLDER` to a fresh empty temporary directory (`%TEMP%\wackops-bench-cold-<run>`), run 5 independent launches with a 5-second cooldown between runs, and gate on both median and `p95 <= 2.0 s`.
6. Warm launch protocol: populate a reusable profile directory with 1 unmeasured warm-up launch, then execute 10 consecutive launches and gate on both median and `p95 <= 1.0 s`.

### 4.2 Main-Thread Responsiveness and Long Tasks

Interaction responsiveness is validated inside the running release binary using browser Performance Observer telemetry driven by an automated interaction script.

1. Attach `PerformanceObserver` listeners for `longtask` (threshold `> 50 ms`) and `event` timing (`durationThreshold: 16`).
2. Exercise core user flows: sidebar navigation, panel resizing, detail drawer open and close, filter input typing, tab switching, and modal dismissal.
3. Require immediate next-frame visual feedback (`<= 16.67 ms` at 60 Hz) for button presses, selection updates, and focus transitions.
4. Fail the benchmark if any main-thread task exceeds `50 ms` during steady-state user interactions.

### 4.3 Virtualized Tables (10,000 Rows)

The table harness uses a deterministic seeded generator producing 10,000 realistic operational records (workloads, nodes, containers, services, and jobs) with mixed status badges, timestamps, tags, and Unicode identifiers.

1. Only visible viewport rows plus a bounded overscan window (for example, 8 to 12 rows) may exist in the DOM at any time.
2. Scrolling benchmark: run a 10-second continuous programmatic and wheel-driven scroll sweep through all 10,000 rows while recording `requestAnimationFrame` frame deltas.
3. Assert sustained `60 fps` (`p95` frame interval `<= 16.67 ms` and fewer than 1% dropped frames).
4. Sort and filter benchmark: run 50 alternating column sorts and multi-token filter updates (text search plus status and namespace facets) and assert `p95 < 100 ms` from input dispatch to committed paint.
5. Heavy indexing or multi-column sorting that risks crossing `16 ms` on the UI thread should execute in a Web Worker or Rust backend index returning sorted row ID slices.

### 4.4 Command Palette (10,000 Indexed Entries)

The command palette harness seeds an index of 10,000 entries spanning commands, resources, workspaces, views, and operational shortcuts, including names with non-ASCII characters.

1. Execute 100 deterministic queries spanning 1-character prefixes, 3-character abbreviations, 8-character substrings, fuzzy typo patterns, and diacritic-sensitive and diacritic-folded queries.
2. Measure end-to-end latency from keystroke event timestamp to rendered result list update.
3. Assert `p95 < 50 ms` across the full query suite with zero main-thread long tasks.
4. Keep the scoring index pre-tokenized in memory (in Rust or a dedicated worker) and render only the top visible slice (virtualized or capped viewport list).

### 4.5 Live Log Viewer Throughput and Bounded Ring Buffer

The log harness validates sustained high-volume ingestion without main-thread starvation or unbounded memory growth.

1. Provide a Rust-side synthetic log emitter capable of producing `5,000 lines/s` steady load and `10,000 lines/s` burst load over Tauri IPC channels (`tauri::ipc::Channel`).
2. Coalesce incoming log lines in Rust (or a dedicated ingestion buffer) on a timer window of at least `50 ms`, guaranteeing `<= 20 batches/s` pushed across the IPC boundary to the renderer.
3. Store active viewer lines in a fixed-capacity `20,000-line` ring buffer with O(1) head and tail overwrite semantics and zero full-array copying on eviction.
4. Run a 5-minute continuous soak at `>= 5,000 lines/s` and assert zero dropped batches beyond ring eviction, UI flush rate `<= 20 batches/s`, steady 60 fps scroll and pause responsiveness, and flat private working set after the buffer fills.

### 4.6 Topology Map (2,000 Nodes / 5,000 Typed Edges)

The topology harness validates rendering smoothness and thread isolation on a seeded graph containing exactly 2,000 nodes and 5,000 typed directed edges.

1. Run force-directed, layered, or hierarchical layout calculations strictly off the UI main thread (either in a Rust tokio blocking pool or a dedicated Web Worker).
2. Transfer layout coordinates via compact typed buffers (`Float32Array` or binary IPC payloads) rather than deep JSON object graphs.
3. Render the viewport using hardware-accelerated Canvas 2D with spatial culling and level-of-detail label suppression when zoomed out.
4. Execute a scripted 10-second pan, zoom-in, zoom-out, and node-selection path while sampling frame intervals.
5. Assert `60 fps` (`p95` frame interval `<= 16.67 ms`) and confirm zero layout CPU time on the renderer main thread via Performance timeline traces.

### 4.7 Memory Footprint and Idle CPU Accounting

Memory and CPU measurements must cover the entire application process tree, never just the Rust executable in isolation.

1. Enumerate the root `wackops.exe` PID and all descendant `msedgewebview2.exe` processes (browser, renderer, GPU, network, and utility processes) belonging to the WackOps user data directory.
2. Sample `Working Set - Private` across the full process tree and sum all members.
3. Idle budget test: launch the release build, wait 30 seconds for initial JIT and WebView2 settle, then sample memory and CPU once per second for 60 seconds with no user input.
4. Assert idle private working set `<= 200 MB` and 60-second mean CPU utilization `<= 1.0%` (total process-tree CPU time divided by wall-clock duration and logical processor count).
5. Loaded budget test: load 5,000 synthetic resources across primary views, open detail inspection and topology once, return to the overview, wait 15 seconds for GC settle, and assert total private working set `<= 350 MB`.

## 5. Tauri 2 Security Architecture and Capabilities

WackOps operates as a local desktop control plane and therefore enforces strict least-privilege isolation between the WebView frontend and the Rust native backend.

### 5.1 Minimum-Privilege Capabilities

Capabilities live in `src-tauri/capabilities/default.json` and follow these binding rules:

1. Bind every capability explicitly to named windows (`"windows": ["main"]`) rather than wildcards.
2. Grant only the exact core Tauri permissions required by the window chrome and custom IPC contract (`core:default`, `core:window:allow-set-title`, and event listening where needed).
3. Prohibit wildcard or broad-scope desktop plugins:
   - Do not enable `tauri-plugin-shell` with arbitrary command or open-URL wildcards.
   - Do not enable `tauri-plugin-fs` with broad scopes (`$HOME/**`, `C:/**`, or arbitrary paths).
   - Do not enable `tauri-plugin-http` with wildcard URL allowlists (`http://*`, `https://*`).
4. Route all operational actions (cluster queries, local kubeconfig discovery, secret reveal, log streaming, exec, port-forward, and diagnostics export) through strongly typed Rust `#[tauri::command]` handlers that validate inputs, enforce allowlists, and sanitize errors.
5. Keep `app.withGlobalTauri` set to `false` so frontend code imports typed APIs explicitly rather than relying on an ambient global bridge.
6. Exclude WebView2 DevTools (`devtools` feature) from release builds.

### 5.2 Strict Content Security Policy (CSP)

`src-tauri/tauri.conf.json` must define an explicit strict CSP under `app.security.csp` and keep `dangerousDisableAssetCspModification: false`.

Recommended production CSP baseline:

```text
default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' asset: https://asset.localhost data: blob:; font-src 'self' data:; connect-src ipc: http://ipc.localhost https://ipc.localhost; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'none'
```

Policy requirements:

- Remote script execution (`http://`, `https://`, `'unsafe-inline'`, `'unsafe-eval'`) is strictly forbidden in `script-src`.
- External network access from the WebView (`connect-src`) is blocked so all network IO traverses audited Rust backend commands.
- `object-src 'none'`, `base-uri 'none'`, `frame-ancestors 'none'`, and `form-action 'none'` prevent plugin injection, base-URI hijacking, clickjacking, and form exfiltration.
- Inline styles (`'unsafe-inline'` in `style-src`) are permitted only for virtualized row positioning transforms and dynamic pane widths.

## 6. Windows 11 Desktop Integration and NSIS Per-User Installer

WackOps targets native, frictionless installation for standard Windows 11 users without administrator rights.

### 6.1 Application Identity and Filesystem Layout

| Attribute | Value |
| --- | --- |
| Display Name | `WackOps` |
| Publisher | `InfoTitans` |
| Subtitle | `Kubernetes & AI Operations` |
| ASCII Slug | `wackops` |
| Executable Name | `wackops.exe` |
| Installer Filename | `WackOps-Setup-<version>-x64.exe` (for example `WackOps-Setup-0.1.0-x64.exe`) |
| Bundle Identifier | `com.wackops.desktop` |
| Per-User Install Directory | `%LOCALAPPDATA%\WackOps` |
| Roaming Config Directory | `%APPDATA%\WackOps` |
| Local Cache / Logs | `%LOCALAPPDATA%\WackOps` |
| WebView2 Data | `%LOCALAPPDATA%\com.wackops.desktop` |
| Start Menu Shortcut | `%APPDATA%\Microsoft\Windows\Start Menu\Programs\WackOps.lnk` |
| Desktop Shortcut (Optional) | `%USERPROFILE%\Desktop\WackOps.lnk` (unchecked by default) |

The product was called Isakoso before.
On the first start, WackOps copies the database from `%APPDATA%\Isakoso` and the window layout from the WebView2 folder of the old bundle identifier `app.isakoso.desktop`, and leaves both originals in place.
It copies the API keys of the copied AI profiles at the same time, and never reads the old ones again, because the old app may have moved a profile to another server since.

### 6.2 NSIS Configuration Requirements

Configure `bundle.windows.nsis` in `src-tauri/tauri.conf.json` with a dedicated UTF-8 NSIS hooks file (`src-tauri/windows/nsis-hooks.nsh`):

1. **Per-user mode (no admin prompt)**: set `installMode: "currentUser"` so NSIS writes `RequestExecutionLevel user`, installs strictly under `%LOCALAPPDATA%`, and registers uninstall metadata under `HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall\`.
2. **Start Menu shortcut**: create `WackOps.lnk` so the app can be found in Start Menu search and pinned.
3. **Optional Desktop shortcut unchecked by default**: configure installer behavior so Desktop shortcuts are not forced onto the user's desktop by default.
4. **Running-instance check**: during upgrade or uninstall, detect running `wackops.exe` processes and prompt cleanly to close the app before replacing files.
5. **Clean uninstall with user-data choice**:
   - Standard uninstall removes the installed application binaries, Start Menu shortcut (`WackOps.lnk`), Desktop shortcut (if present), and `HKCU` uninstall registry entry.
   - Standard uninstall preserves `%APPDATA%\WackOps` and `%LOCALAPPDATA%\WackOps` by default so accidental uninstalls or manual reinstalls do not wipe user settings or workspace metadata.
   - The uninstaller offers an opt-in option to remove local application data.
6. **Compression and Size Control (`<= 25 MB`)**:
   - Set NSIS `compression: "lzma"`.
   - Configure `[profile.release]` in `src-tauri/Cargo.toml` with `lto = "thin"`, `codegen-units = 1`, `strip = "symbols"`, `panic = "abort"`, and `opt-level = "s"` (or `"z"` if needed while meeting runtime perf budgets).
   - Strip `.map` source maps from the packaged frontend `dist/` directory and verify no test fixtures or uncompressed assets bloat the bundle.

## 7. WebView2 Distribution Strategy

### 7.1 Default Online Installer (`downloadBootstrapper`)

The primary release installer (`WackOps-Setup-<version>-x64.exe`) uses Tauri's `webviewInstallMode: { type: "downloadBootstrapper" }`.

- On Windows 11 (including the reference Build 26300 machine with Evergreen WebView2 159.0.4402.78), the bootstrapper checks the registry, detects the installed Evergreen runtime, and performs zero network calls.
- On older or customized Windows systems missing Evergreen WebView2, the bootstrapper downloads Microsoft's Evergreen runtime installer automatically.
- Keeping the WebView2 runtime external to the default installer preserves the `<= 25 MB` base installer budget and allows Windows Update to deliver WebView2 security patches independently.

### 7.2 Offline and Air-Gapped Deployment Strategy

Environments without outbound internet access have two documented deployment paths:

1. **Recommended enterprise path (pre-staged Evergreen runtime)**: administrators download Microsoft's official `MicrosoftEdgeWebView2RuntimeInstallerX64.exe` (Evergreen Standalone Installer) once, deploy it silently (`MicrosoftEdgeWebView2RuntimeInstallerX64.exe /silent /install`), and then run the standard `WackOps-Setup-<version>-x64.exe` completely offline.
2. **Optional self-contained offline build variant**: when an air-gapped site requires a single-file installer, maintainers can build with `webviewInstallMode: { type: "offlineInstaller" }` and publish the result as `WackOps-Setup-<version>-x64-offline.exe`.
   This offline variant embeds Microsoft's Evergreen Standalone Installer and is explicitly exempted from the `25 MB` base installer size budget.

## 8. Code Signing, Integrity, and SmartScreen Policy

WackOps follows an honest, zero-fabrication trust policy.

1. **No fabricated certificates**: never generate self-signed certificates, fake root CAs, or synthetic trust claims for release binaries.
2. **Honest unsigned labeling**: until a legitimate Authenticode certificate is provisioned, every release artifact is explicitly labeled `UNSIGNED` in build logs, `release-metadata.json`, and release notes.
3. **Mandatory SHA-256 checksums**: every release build generates `SHA256SUMS.txt` containing lowercase SHA-256 hashes for `WackOps-Setup-<version>-x64.exe` and companion artifacts so users can verify integrity with `Get-FileHash -Algorithm SHA256`.
4. **Windows SmartScreen advisory**: release notes for unsigned builds must explicitly note that Windows Defender SmartScreen may warn on unsigned executables, and instruct users to verify `SHA256SUMS.txt` and evaluate publisher trust according to their organization's policy.
5. **CI Authenticode hook readiness**:
   - `scripts/build-windows.ps1` supports optional Authenticode signing activated only when CI secret environment variables are present.
   - Signing secrets are never printed, logged, or committed to source control.
   - When signing secrets are absent, the script skips signing cleanly, records `"signed": false` in `release-metadata.json`, and emits a clear unsigned warning.

## 9. Deterministic Build Pipeline (`scripts/build-windows.ps1`)

The canonical Windows release build script (`scripts/build-windows.ps1`) orchestrates the full repeatable build and verification sequence:

1. **Preflight checks**: verify `rustc`, `cargo`, `node`, `pnpm`, MSVC build tools, and installed WebView2 runtime version.
2. **Version alignment check**: assert that `package.json`, `src-tauri/Cargo.toml`, and `src-tauri/tauri.conf.json` declare the exact same semantic version.
3. **Frontend production build**: run `pnpm install --frozen-lockfile` and `pnpm build`.
4. **Tauri NSIS bundle**: run `pnpm tauri build --bundles nsis` targeting `x86_64-pc-windows-msvc`.
5. **Artifact normalization**: copy the produced NSIS installer to `dist/release/WackOps-Setup-<version>-x64.exe`.
6. **Optional Authenticode signing**: invoke the configured signing hook if secret env vars are present; otherwise log honest `UNSIGNED` status.
7. **Size budget enforcement**: verify installer byte size is `<= 26,214,400` bytes (`25 MB`) for the default online installer.
8. **Integrity manifest**: generate `dist/release/SHA256SUMS.txt` and `dist/release/release-metadata.json`.
