# Local Development: Run, Debug, and Iterate

How to build and run `nuo-server` from a source checkout, keep dev state isolated
from the production instance, and run the test tiers.

## Inner Loop

```bash
cargo check --workspace --all-targets
NUO_HOME=$(mktemp -d) cargo run --locked --bin nuo-server -- --port 0
```

Before pushing:

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo nextest run --workspace --locked --profile unit
```

## Service Install from a Checkout (Linux)

These commands affect the real user service. Read the [maintenance and rollback procedure](../../deploy/README.md) first.

```bash
./scripts/dev/build-install-restart.sh
./scripts/dev/build-install-restart.sh --no-build
./scripts/dev/uninstall.sh
```

The script owns only this repository's binary and user service; plugin
management and other clients install through their own repositories.

## Dev Sandbox

Use an explicit absolute instance directory and an ephemeral TCP port.
Run these in two terminals with the same value of `NUO_HOME`.

```bash
export NUO_HOME=$(mktemp -d)
echo "$NUO_HOME"
cargo run --locked --bin nuo-server -- --port 0
```

## Connecting Clients

In the second terminal export the printed path as `NUO_HOME`, then run

```bash
cargo run --locked --manifest-path ../nuo-cli/Cargo.toml --bin nuo -- status --check --json
```

For remote operation supply `NUO_TOKEN` through the environment and use
`nuo status --check --remote wss://nuo.example.com --json`.

## Testing

See [Testing](testing.md).
