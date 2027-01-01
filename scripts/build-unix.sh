#!/usr/bin/env bash
# Checks, tests and builds the WackOps installers for the computer it runs on (macOS or Linux), and
# puts them with their checksums into dist/release/. On Windows, use build-windows.ps1.
# Option: --skip-tests
set -euo pipefail
cd "$(dirname "$0")/.."

# Absolute, because cargo and tauri run in different folders
CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-src-tauri/target}"
case "$CARGO_TARGET_DIR" in /*) ;; *) CARGO_TARGET_DIR="$PWD/$CARGO_TARGET_DIR" ;; esac
export CARGO_TARGET_DIR

case "$(uname -s)" in
  Darwin) system=macos; bundles=dmg; types=(.dmg) ;;
  Linux) system=linux; bundles=deb,rpm,appimage; types=(.deb .rpm .AppImage) ;;
  *) echo "This script is for macOS and Linux." >&2; exit 1 ;;
esac

case "${1:-}" in
  "")
    pnpm typecheck
    pnpm lint
    pnpm test
    cargo clippy --locked --manifest-path src-tauri/Cargo.toml --workspace --all-targets -- -D warnings
    cargo test --locked --manifest-path src-tauri/Cargo.toml --workspace
    ;;
  --skip-tests) ;;
  *) echo "Unknown option: $1" >&2; exit 2 ;;
esac

bundle="$CARGO_TARGET_DIR/release/bundle"
# Otherwise installers of an earlier version would be collected too
rm -rf "$bundle"
pnpm tauri build --bundles "$bundles"

release="dist/release/$system-$(uname -m)"
rm -rf "$release"
mkdir -p "$release"
for type in "${types[@]}"; do
  cp "$bundle"/*/*"$type" "$release/"
done
cd "$release"
if command -v sha256sum > /dev/null; then sums=$(sha256sum -- *); else sums=$(shasum -a 256 -- *); fi
echo "$sums" | tee SHA256SUMS.txt
echo "UNSIGNED installers are in $release"
