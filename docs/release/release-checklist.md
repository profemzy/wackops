# Windows Release Verification Checklist

This checklist gates every Windows x64 release of WackOps - Kubernetes & AI Operations.
Complete every section in order using real command output and attach the generated evidence files (`SHA256SUMS.txt`, `release-metadata.json`, and `perf-report.json`) to the release record.

## 1. Release Identification

| Field | Value |
| --- | --- |
| Release Version | `0.1.0` |
| Git Commit SHA | `<commit-sha>` |
| Build Timestamp (UTC) | `<YYYY-MM-DDTHH:MM:SSZ>` |
| Reference Host | `i7-12850HX / 31.6 GB RAM / Windows 11 Pro Build 26300` |
| WebView2 Runtime | `159.0.4402.78` |
| Toolchain | `Rust 1.101.0 / Node 26.15.1 / pnpm 12.29.0 / VS 2022 MSVC` |
| Primary Artifact | `WackOps-Setup-0.1.0-x64.exe` |
| Signing Status | `UNSIGNED` or `SIGNED (Authenticode verified)` |

## 2. Pre-Flight Repository and Toolchain Checks

- [ ] Confirm `git status` is clean with zero untracked build artifacts or uncommitted local edits.
- [ ] Confirm semantic version matches identically across `package.json`, `src-tauri/Cargo.toml`, and `src-tauri/tauri.conf.json`.
- [ ] Confirm toolchain versions (`rustc --version`, `node --version`, `pnpm --version`) match or intentionally supersede the reference baseline.
- [ ] Confirm all unit, integration, and frontend typecheck/lint checks pass (`cargo test --workspace`, `cargo clippy --workspace --all-targets -- -D warnings`, `pnpm lint`, `pnpm typecheck`, `pnpm test`).

## 3. Tauri 2 Security and Capability Audit

- [ ] Inspect `src-tauri/capabilities/default.json` and confirm every capability is scoped to explicit window labels (`"windows": ["main"]`) with no wildcard window targets.
- [ ] Confirm no `tauri-plugin-shell`, `tauri-plugin-fs`, or `tauri-plugin-http` wildcard permissions exist in `Cargo.toml` or `src-tauri/capabilities/`.
- [ ] Inspect `src-tauri/tauri.conf.json` and confirm `app.security.csp` enforces `default-src 'self'`, `script-src 'self'`, IPC-only `connect-src`, `object-src 'none'`, `base-uri 'none'`, `frame-ancestors 'none'`, and `form-action 'none'`.
- [ ] Confirm `app.withGlobalTauri` is `false`.
- [ ] Confirm WebView2 DevTools are disabled in the release binary and no `.map` source maps, secrets, tokens, or test certificates exist in the build output.

## 4. Build, Size Budget, Checksums, and Signing Verification

- [ ] Run `scripts/build-windows.ps1` and confirm exit code `0`.
- [ ] Confirm `dist/release/WackOps-Setup-<version>-x64.exe` exists with exact ASCII naming.
- [ ] Confirm `WackOps-Setup-<version>-x64.exe` file size is `<= 25 MB` (`<= 26,214,400` bytes).
- [ ] Confirm `dist/release/SHA256SUMS.txt` exists and matches `Get-FileHash -Algorithm SHA256`.
- [ ] Confirm `dist/release/release-metadata.json` accurately records version, Git SHA, byte size, SHA-256 digest, and signing status.
- [ ] Verify honest signing status with `Get-AuthenticodeSignature`:
  - [ ] If **UNSIGNED**: confirm `Status` is `NotSigned`, confirm no self-signed or fabricated certificate was used, and confirm release notes state `UNSIGNED` status plus the SmartScreen note.
  - [ ] If **SIGNED**: confirm `signtool verify /pa /v` passes with a valid RFC 3161 timestamp.

## 5. Windows 11 Installer and Desktop Integration Checks

Execute all steps below under a standard (non-administrator) Windows 11 user account.

- [ ] Launch `WackOps-Setup-<version>-x64.exe` and confirm zero UAC elevation prompt appears.
- [ ] Confirm installation completes into the per-user directory under `%LOCALAPPDATA%` and registers under `HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall\`.
- [ ] Confirm installing with default options creates Start Menu shortcut `%APPDATA%\Microsoft\Windows\Start Menu\Programs\WackOps.lnk`.
- [ ] Launch WackOps from the Start Menu and verify window title (`WackOps - Kubernetes & AI Operations`), taskbar icon, HiDPI clarity (100% / 125% / 150%), and clean startup.
- [ ] On a machine with Isakoso data, install WackOps and confirm that settings, Projects, AI profiles, Session Activity, saved API keys, theme and window layout are there, and that Isakoso still opens with its own data.
- [ ] Uninstall Isakoso afterwards and confirm that WackOps keeps working with all of its data.
- [ ] Confirm uninstall removes binaries, shortcuts, and registry entries cleanly while respecting user-data choice.

## 6. Performance Budget Gate Verification

| Check | Budget Gate | Measured Result | Pass / Fail |
| --- | --- | --- | --- |
| Cold launch (fresh WebView2 profile) | <= 2.0 s | `<value>` | `[ ]` |
| Warm launch (warmed profile) | <= 1.0 s | `<value>` | `[ ]` |
| Virtualized table sort and filter (10,000 rows) | p95 < 100 ms | `<value>` | `[ ]` |
| Command palette search (10,000 entries) | p95 < 50 ms | `<value>` | `[ ]` |
| Live log stream ingestion and coalescing | >= 5,000 lines/s, <= 20 batches/s | `<value>` | `[ ]` |
| Topology map layout and pan/zoom (2,000 nodes / 5,000 edges) | 60 fps sustained, off-main-thread layout | `<value>` | `[ ]` |
| Idle memory (full process tree) | <= 200 MB | `<value>` | `[ ]` |
| Base NSIS installer size | <= 25 MB | `<value>` | `[ ]` |

## 7. Release Notes and Independent Sign-Off

- [ ] Confirm release notes clearly display version, changelog summary, `SHA256SUMS.txt` digest, honest signing status, SmartScreen note (if unsigned), and offline WebView2 guidance.
- [ ] Confirm an independent reviewer verified the release diff, capability files, build output, and test results.
