#!/usr/bin/env bash
# Compile, package and exercise generated examples in a disposable directory.
set -euo pipefail
server=$(realpath "$1")
cd -- "$(dirname -- "${BASH_SOURCE[0]}")"
root=$(cd ../.. && pwd)
toolchain=$(rustup show active-toolchain)
export RUSTUP_TOOLCHAIN="${toolchain%% *}"
scratch=$(mktemp -d)
trap 'rm -rf -- "$scratch"' EXIT
export NUO_HOME="$scratch/home" NUO_DEV=0
export CARGO_TARGET_DIR="$root/target/template-test" CARGO_PROFILE_DEV_DEBUG=0
cd "$scratch"
for kind in agent role workflow extension provider tool-stdio; do
    "$server" plugin init "demo-$kind" --kind "$kind" --sdk-path "$root/nuo-lib"
    if "$server" plugin init "demo-$kind" --kind "$kind" --sdk-path "$root/nuo-lib" 2>/dev/null; then
        echo "unexpected overwrite" >&2
        exit 1
    fi
done
cargo test --manifest-path demo-provider/wasm/Cargo.toml
cargo build --manifest-path demo-provider/wasm/Cargo.toml --release --target wasm32-unknown-unknown
cp "$CARGO_TARGET_DIR/wasm32-unknown-unknown/release/demo_provider_provider.wasm" demo-provider/plugin.wasm
"$server" plugin test demo-provider --hook fetch_usage --input '{"base_url":"https://example.invalid"}' | python3 -c 'import json,sys; assert json.load(sys.stdin)["quota"]["total_balance"]==4.5'
cargo test --manifest-path demo-tool-stdio/Cargo.toml
cargo build --manifest-path demo-tool-stdio/Cargo.toml
mkdir demo-tool-stdio/bin
cp "$CARGO_TARGET_DIR/debug/demo-tool-stdio" demo-tool-stdio/bin/
for dir in demo-agent demo-role demo-provider demo-tool-stdio; do
    "$server" plugin check "$dir"
    "$server" plugin pack "$dir" --out dist
    test -s "dist/$dir/package.sha256"
done
for dir in demo-workflow demo-extension; do
    "$server" plugin check "$dir"
    "$server" plugin pack "$dir" --out dist
    "$server" plugin verify "$dir" --cases "$dir/cases.json" --artifact "dist/$dir"
done
printf '%s\n' '{"kind":"request","id":1,"method":{"op":"initialize","protocol_version":2}}' |
    dist/demo-tool-stdio/bin/demo-tool-stdio |
    python3 -c 'import json,sys; assert json.load(sys.stdin)["result"]["tools"][0]["name"]=="demo_tool_stdio"'
