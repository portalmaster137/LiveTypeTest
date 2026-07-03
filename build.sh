#!/usr/bin/env bash
# Build livechat for both Linux and Windows in one command.
#
#   ./build.sh                # debug builds for both targets
#   ./build.sh --release      # release builds for both targets
#   ./build.sh --release -p livechat-protocol   # extra args pass through to both
#
# Linux  -> native `cargo build`      (host: x86_64-unknown-linux-gnu)
# Windows-> `cross build`             (x86_64-pc-windows-gnu, via cross-rs/Docker)
#
# Exits non-zero if either build fails. Artifacts land under target/<triple>/{debug,release}/.

set -euo pipefail

LINUX_TARGET="x86_64-unknown-linux-gnu"
WINDOWS_TARGET="x86_64-pc-windows-gnu"

if ! command -v cross >/dev/null 2>&1; then
    echo "error: 'cross' not found on PATH. Install it: cargo install cross" >&2
    exit 1
fi

echo "==> Building Linux  (${LINUX_TARGET}) via cargo"
cargo build --target "${LINUX_TARGET}" "$@"

echo "==> Building Windows (${WINDOWS_TARGET}) via cross"
cross build --target "${WINDOWS_TARGET}" "$@"

echo
echo "==> Done. Artifacts:"
# Resolve debug vs release from the args so we point at the right subdir.
profile="debug"
for arg in "$@"; do
    case "$arg" in
        --release|-r) profile="release" ;;
    esac
done
echo "    target/${LINUX_TARGET}/${profile}/livechat"
echo "    target/${WINDOWS_TARGET}/${profile}/livechat.exe"