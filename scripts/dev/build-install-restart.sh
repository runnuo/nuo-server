#!/usr/bin/env bash
# Build without touching the running service. The installer owns the cutover.
set -euo pipefail
if [[ $# -gt 1 || ( $# -eq 1 && $1 != --no-build ) ]]; then
    echo "Usage: $0 [--no-build]" >&2
    exit 2
fi
[[ -z ${NUO_HOME:-} ]] || { echo 'Unset NUO_HOME to manage the per-user server.' >&2; exit 2; }
repo="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)"
target="${CARGO_TARGET_DIR:-target}"
[[ $target == /* ]] || target="$repo/$target"
if [[ ${1:-} != --no-build ]]; then
    (cd "$repo" && cargo build --locked --release --bin nuo-server)
fi
exec python3 "$repo/scripts/dev/upgrade.py" "$target/release/nuo-server"
