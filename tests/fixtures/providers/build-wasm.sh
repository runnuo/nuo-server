#!/usr/bin/env bash
# Build Provider regression fixtures without modifying the source tree.
set -euo pipefail
cd -- "$(dirname -- "${BASH_SOURCE[0]}")"
target=wasm32-unknown-unknown
output="$PWD/../../../target/fixture-wasm"
mkdir -p "$output"
# Cargo searches the invocation directory for config. The host's patches
# would add unused entries to the independent guests' locked manifests.
# Resolve rustup here so leaving the workspace keeps the toolchain that
# received the WebAssembly target, even when the user's default differs.
toolchain=$(rustup show active-toolchain)
export RUSTUP_TOOLCHAIN="${toolchain%% *}"
fixtures=$PWD
scratch=$(mktemp -d)
trap 'rmdir -- "$scratch"' EXIT
for manifest in */wasm/Cargo.toml; do
    id=${manifest%%/*}
    (cd "$scratch" && cargo build --locked --release --target "$target" \
        --target-dir "$output/build" --manifest-path "$fixtures/$manifest")
    artifact="$output/build/$target/release/nuo_provider_plugin_${id//-/_}.wasm"
    if ! cmp -s "$artifact" "$output/$id.wasm"; then
        cp "$artifact" "$output/$id.wasm"
    fi
done
