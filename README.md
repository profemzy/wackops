# WackOps - Kubernetes & AI Operations

**Take the wack out of ops.**

By InfoTitans ([wackops.com](https://wackops.com) | [infotitans.com](https://infotitans.com)).

WackOps is a native desktop workbench for Kubernetes on Windows, macOS and Linux.
It is made for clusters that run GPU and AI workloads next to everything else.
It shows what a change affects before you make it, respects GitOps, and works without an account, an agent in the cluster or an AI service.
Built with Rust, Tauri 2 and React.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/gpu-dark.webp">
  <img src="docs/images/gpu-light.webp" alt="The GPU and AI page: 3 of 4 GPUs in use, a Kueue queue, a Pod that waits for 4 GPUs with the reason, and a node that shows which model holds which GPU">
</picture>

All pictures show the demo cluster that comes with WackOps.
To try it without a cluster of your own, press "Launch Demo Sandbox" on the first page.

## What It Does

### GPUs and AI services

- Shows who holds the GPUs, what waits for them and why, and what is free on one node.
- Knows whole GPUs, shares (time-slicing and MPS) and MIG partitions.
- Reads GPUs from device plugins and from Dynamic Resource Allocation (DRA, Kubernetes 1.34 or newer), also if both are in one cluster.
- Follows the start of a model server: copying model files, loading the model, ready or failed.
- Lists KServe, NVIDIA NIM and Ray services, what KEDA does with them, and the GPU queues of Kueue.
- Shows live memory, load, temperature, power and errors from NVIDIA's DCGM exporter, if you turn it on.

### Preview of every change

- A change shows its differences, your permissions, a dry run on the server, and what else it affects: Pods, Services, routes, autoscalers and GPUs.
- Warns if the new Pods of a change may not find a free GPU.
- The Dependency Map simulates a delete, a restart or scaling to 0 without changing anything.

**Before you scale `checkout-api` to 0:** Argo CD can undo it, and the Service and its Ingress have no Pods left.
You can take the same change to Git as a patch instead.

<table>
  <tr>
    <td valign="top">
      <picture>
        <source media="(prefers-color-scheme: dark)" srcset="docs/images/preview-dark.webp">
        <img src="docs/images/preview-light.webp" alt="Preview of scaling a Deployment to 0: managed by Argo CD, permission and dry run passed, and the Service, the Ingress and the Pods that it affects">
      </picture>
    </td>
    <td valign="top">
      <picture>
        <source media="(prefers-color-scheme: dark)" srcset="docs/images/patch-dark.webp">
        <img src="docs/images/patch-light.webp" alt="The same change as a Kustomize patch for Git, with tabs for a JSON Patch and the text of a pull request">
      </picture>
    </td>
  </tr>
</table>

**The same change as a simulation on the Dependency Map:** it marks what the change affects, and changes nothing.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/map-dark.webp">
  <img src="docs/images/map-light.webp" alt="Part of the Dependency Map: the Deployment checkout-api is selected, its Ingress, Service and two Pods are marked, and the rest is dimmed">
</picture>

### GitOps

- Names the Argo CD Application, Flux object or Helm release that manages an object, and warns that it can undo a live change.
- Turns an edit into a patch for your Git repository, also in Read-Only mode.

### Incidents, with optional AI

- Incident Lens finds problems with fixed rules, shows the evidence and says what to check next.
- If you connect an OpenAI-compatible model, local or hosted, it can explain incidents, logs, YAML and GPU problems, and cite what it read.
- AI is off by default and has no access to your cluster.
  It only gets redacted data, which you can look at first unless you turn that off, and it cannot change anything itself.

**An incident with its evidence, and what the AI would get:** each attachment has a preview, and you can leave it out.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/incident-dark.webp">
  <img src="docs/images/incident-light.webp" alt="Incident Lens shows why a Pod finds no node with 4 free GPUs. Next to it, the AI request lists its 5 attachments, the local model and the number of tokens, with the buttons Dismiss and Send">
</picture>

### Everyday Kubernetes work

- Workloads, networking, configuration, storage, nodes, events and custom resources.
- Logs, exec, port forwarding, YAML editing, rollout restarts and scaling.
- Helm releases and their differences, and "Can I?" checks for RBAC.
- Several kubeconfig files and clusters, projects, search, and a local record of your actions.

## Why WackOps

| You want to know | Often needs | In WackOps |
| --- | --- | --- |
| Why does this Pod not get a GPU? | `kubectl describe` for Pods and nodes, and adding up GPU requests by hand | The GPU & AI page shows how many GPUs are free on each node, who holds them and the reason |
| What breaks if I restart or delete this? | Following owners, selectors and routes by hand | The preview and the Dependency Map list the affected objects |
| Will Argo CD or Flux undo my change? | Reading labels and annotations | The object names its owner, and the edit becomes a patch for Git |
| Is this zero really a zero? | Checking permissions and the connection | Unknown values are shown as unknown, with the reason |
| Can I use AI without sending Secrets? | Cleaning up the text yourself | Values of Secret objects are never sent, other text is redacted, and you can look at the request first |

## Core Principles

- **No external CLI dependency:** Resource reads, YAML inspection, pod logs, pod exec, port-forwarding, Helm v3 Secret decoding, RBAC checks (`SelfSubjectAccessReview`), and guarded mutations run natively in Rust via `kube-rs` and `rustls` without requiring `kubectl` or `helm` on `PATH`.
- **Truth over optimism:** Every view, count, badge, and toast derives from a 9-state `RequestState` machine (`idle`, `loading`, `live`, `refreshing`, `stale`, `offline`, `unauthorized`, `not_found`, `error`).
  Offline, forbidden, and error states display `--` instead of a misleading `0`.
- **Strict context and scope isolation:** Every query and stream carries `(contextId, generation, scope)`.
  Switching contexts immediately resets Write Mode to Read-Only, cancels superseded streams, and clears the resource inspector.
- **Read-Only default with guarded writes:** Mutations require explicit per-context Write Mode, server-side RBAC preflight, a structured semantic diff preview with server-side dry-run, explicit confirmation (including typed resource-name confirmation for destructive changes), and a redacted Session Activity record.
- **Warm Precision design and WCAG 2.2 AA accessibility:** Bundled local fonts (`IBM Plex Sans`, `Noto Sans`, `JetBrains Mono`) with wide Unicode coverage for names from your clusters, high-contrast light and dark themes, icon-plus-text status cues, keyboard-first navigation (`Ctrl+K`, `Ctrl+F`, `?`, `Esc`, arrow keys), reduced motion, and Windows High Contrast support.

## Workspace Layout

```text
src/                             React 19 + TypeScript (strict) + Vite UI
src-tauri/                       Tauri 2 native host and Cargo workspace
  crates/wackops-domain/         Pure domain models, RequestState, IPC DTOs
  crates/wackops-kube/           Multi-file kubeconfig, kube-rs/rustls client, Helm v3, RBAC, mutations
  crates/wackops-engine/         Per-context isolated engine, generation guards, fuzzy search, demo sandbox
  crates/wackops-storage/        Bundled SQLite for prefs, Projects, redacted Activity
  crates/wackops-graph/          Dependency graph, effects of a change, GPUs, Incident Lens
  crates/wackops-diagnostics/    Secret redactor, rolling logs, zip exporter
  crates/wackops-ai/             Optional client for OpenAI-compatible models, redacted context, citations
docs/adr/                        Architecture Decision Records
docs/design/                     Warm Precision design system and accessibility specification
docs/release/                    Performance budgets, packaging, release checklist
scripts/build-unix.sh            Checks and installers for macOS and Linux
scripts/build-windows.ps1        Repeatable Windows x64 NSIS build, checksum, and size-budget script
```

## Prerequisites

- Rust, Node.js 22+ and `pnpm`
- **Windows 10 / 11 x64:** Rust MSVC toolchain (`x86_64-pc-windows-msvc`), Visual Studio Build Tools 2022, and Microsoft Edge WebView2 Runtime (preinstalled on Windows 11)
- **macOS 13+:** Xcode Command Line Tools
- **Linux:** `build-essential curl file libayatana-appindicator3-dev libdbus-1-dev librsvg2-dev libssl-dev libwebkit2gtk-4.1-dev libxdo-dev patchelf pkg-config xdg-utils` (names on Ubuntu and Debian).
  Saved AI keys also need a running Secret Service, for example GNOME Keyring or KWallet.

## Development, Testing, and Packaging

```shell
# Install frontend dependencies
pnpm install

# Run frontend typecheck, ESLint, Vitest unit tests, and Vite production build
pnpm typecheck
pnpm lint
pnpm test
pnpm build

# Run Rust workspace tests and clippy
cargo test --manifest-path src-tauri/Cargo.toml --workspace
cargo clippy --manifest-path src-tauri/Cargo.toml --workspace --all-targets -- -D warnings

# Run desktop app in development mode
pnpm tauri dev

# Check, test and build the installers for the system you are on into dist/release/
# macOS and Linux
scripts/build-unix.sh
# Windows
powershell -ExecutionPolicy Bypass -File scripts/build-windows.ps1
```

## Where WackOps Keeps Its Data

| | Windows | macOS | Linux |
| --- | --- | --- | --- |
| Settings, Projects, Activity | `%APPDATA%\WackOps` | `~/Library/Application Support/WackOps` | `~/.config/WackOps` |
| Logs | `%LOCALAPPDATA%\WackOps\logs` | `~/Library/Application Support/WackOps/logs` | `~/.local/share/WackOps/logs` |
| AI API keys | Credential Manager | Keychain | Secret Service |

## Release Artifacts and Signing

`.github/workflows/release.yml` builds the Windows and macOS installers on GitHub and puts them into a draft release with one `SHA256SUMS.txt`.
It runs only when someone starts it under Actions > Release > Run workflow, never on a push or a pull request.
Install and try the files from the draft before you publish it.

You can also build each installer on a computer that runs that system.
The scripts put it into `dist/release/`, together with a checksum file.

| System | Files |
| --- | --- |
| Windows x64 | `.exe` installer |
| macOS 13+, with the same processor type (Apple silicon or Intel) as the Mac that built it | `.dmg` |
| Linux, with the same or a newer glibc than the computer that built it | `.deb`, `.rpm`, `.AppImage` |

These files are not signed by a known publisher.
macOS blocks the app on its first start until you allow it under System Settings > Privacy & Security.

For a Windows release, `scripts/build-windows.ps1` emits:

- `dist/release/WackOps-Setup-<version>-x64.exe` (per-user NSIS installer, zero UAC prompt, Start Menu shortcut `WackOps`, base size budget `<= 25 MB`)
- `dist/release/SHA256SUMS.txt`
- `dist/release/release-metadata.json`

Unless a signing tool is configured with `WACKOPS_SIGN_TOOL`, release artifacts are explicitly labeled `UNSIGNED`.
Windows Defender SmartScreen may warn on unsigned executables; verify `SHA256SUMS.txt` with `Get-FileHash -Algorithm SHA256` before installation.

## License

WackOps is open source under the [Apache License 2.0](LICENSE).
You may use, change and share it, also commercially.
If you share it, include the license and the notices in [NOTICE](NOTICE), and mark the files you changed.
The [LICENSE](LICENSE) has the exact terms.
The license gives no right to use the names and logos of WackOps and InfoTitans as trademarks.
