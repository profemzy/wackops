# WackOps - Kubernetes & AI Operations

By InfoTitans ([wackops.com](https://wackops.com) | [infotitans.com](https://infotitans.com)).

Native desktop Kubernetes operations workbench for Windows, macOS and Linux, built with Rust, Tauri 2, and React/TypeScript.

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
  crates/wackops-graph/          Typed Kubernetes dependency graph with provenance and Incident Lens
  crates/wackops-diagnostics/    Secret redactor, rolling logs, zip exporter
docs/adr/                        Architecture Decision Records
docs/design/                     Warm Precision design system and accessibility specification
docs/release/                    Performance budgets, Windows packaging spec, release checklist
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

## Upgrading from Isakoso

WackOps was called Isakoso before.
It installs next to the old app as a separate program.

- Close the old app before you start WackOps for the first time.
- On the first start, WackOps copies your settings, Projects, AI profiles with their API keys, and Session Activity from the old app, and the window layout.
  The old folder, `%APPDATA%\Isakoso`, stays as a backup.
  Changes that you make in the old app after that are not copied.
- Deleting an API key in WackOps, or moving its profile to another server, also deletes the copy that the old app saved in Windows Credential Manager.
- After you have checked that everything is there, uninstall the old app.
  Its data folder stays until you delete it.
  Early versions saved the output of failed Pod commands there, so delete the folder when you no longer need the backup.

## Where WackOps Keeps Its Data

| | Windows | macOS | Linux |
| --- | --- | --- | --- |
| Settings, Projects, Activity | `%APPDATA%\WackOps` | `~/Library/Application Support/WackOps` | `~/.config/WackOps` |
| Logs | `%LOCALAPPDATA%\WackOps\logs` | `~/Library/Application Support/WackOps/logs` | `~/.local/share/WackOps/logs` |
| AI API keys | Credential Manager | Keychain | Secret Service |

## Release Artifacts and Signing

There are no automated builds.
Build each installer on a computer that runs that system.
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
