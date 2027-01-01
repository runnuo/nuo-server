# Local Verification (`nuo-server`)

How to run, isolate, and verify `nuo-server` from a source checkout: the inner
loop, the dev sandbox, the test tiers, plugin validation, the Wire fixture,
release checks, and the linked development worktree.

Run development and plugin commands from `runnuo/workspace/nuo-server-local/`.
Use `runnuo/main/nuo-server/` for the release checks in section 7.
In a flat CI checkout, the CLI sibling is `../nuo-cli`.

---

## 1. Inner Loop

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

---

## 2. Dev Sandbox

Use an explicit absolute instance directory and an ephemeral TCP port. Run
these in two terminals with the same value of `NUO_HOME`:

```bash
export NUO_HOME=$(mktemp -d)
echo "$NUO_HOME"
cargo run --locked --bin nuo-server -- --port 0
```

Every artifact — config, state, data, cache, and the instance discovery record —
stays under `<NUO_HOME>/nuo-server/`; the server listens on `127.0.0.1` plus a
Unix socket inside the instance directory. The server has no automatic dev
sandbox: always pass an explicit `NUO_HOME` and never point development runs at
the production instance.

### Connecting clients

In the second terminal export the printed path as `NUO_HOME`, then run:

```bash
(cd ../nuo-cli-local && cargo run --locked --bin nuo -- status --check --json)
```

For remote operation supply `NUO_TOKEN` through the environment and use
`nuo status --check --remote wss://nuo.example.com --json`.

---

## 3. Test Tiers

Use the smallest test that reproduces the behavior. Keep implementation checks
beside the code under `#[cfg(test)]`. Use one `tests/integration/main.rs` entry
per package for public API interactions. Put real process scenarios under
`tests/e2e/main.rs` in packages that ship binaries. Keep helpers local until
multiple suites actually share them.

The [integration suite](../../../tests/integration/main.rs) stages packages in
temporary directories and uses the real loader. The
[E2E suite](../../../tests/e2e/main.rs) launches the daemon and CLI with a private
home and a local model stub. The nextest setup script builds both binaries. Only
this layer needs a sibling CLI checkout. The model-routing integration process
owns catalog replacement tests. The shared
[provider helpers](../../../tests/fixtures/providers.rs) compile only into unit
tests.

Install `cargo-nextest` and run from this repository. The
[profiles](../../../.config/nextest.toml) isolate each test in a separate process,
bound its runtime and disable retries. A test must pass alone, without relying
on another test's initialization. Use disposable storage and private endpoints.
Keep user credentials and live services out of automated runs.

```sh
cargo nextest run --locked --workspace --profile unit
cargo nextest run --locked --workspace --profile integration
cargo nextest run --locked --workspace --profile e2e
cargo test --locked --workspace --doc
```

Build external prerequisites before starting a suite. Test functions must not
invoke Cargo. Document the command for every gated test and keep its invocation
in the owning workflow.

---

## 4. Plugin Validation

Unit tests parse provider declarations without compiled guests. The default
integration run checks directory replacement, declarative loading and
missing-module rejection. CI also runs the following checks against compiled
local guests. Every WASM package must start with pending admission. The offline
hook probe uses the diagnostic sandbox.

```sh
rustup target add wasm32-unknown-unknown
bash tests/fixtures/providers/build-wasm.sh
cargo nextest run --locked --workspace --run-ignored only -E 'binary(integration) | test(regression_guests_open_in_server_sandbox)'
```

The optional sibling checks use actual plugin distributions. Build them in their
own repositories first. Set `NUO_LIB` per build to the [matching SDK](../internals/plugins.md).
Filesystem uses SDK 0.0.1 and Antigravity and Web use 0.0.2.

```sh
(cd ../nuo-ext-antigravity && python3 ../nuo-server-local/scripts/plugin.py build)
NUO_TEST_PROVIDER_PACKAGE="$PWD/../nuo-ext-antigravity/dist/antigravity" cargo test --locked -p nuo-plugin-host --lib source_guests_open_in_server_sandbox -- --ignored
(cd ../nuo-ext-filesystem && python3 ../nuo-server-local/scripts/plugin.py build)
NUO_TEST_FILESYSTEM_PACKAGE="$PWD/../nuo-ext-filesystem/dist/filesystem" cargo test --locked -p nuo-plugin-host --test native_stdio -- --ignored --exact native_stdio
```

The native test owns its private child process. Run the parent only.

The optional scheduled Web test uses the real Web executable, a local
SearXNG fixture and a loopback model. A temporary copy of the manifest
disables hosted search by default and removes credential environment
bindings. It needs no account or public site.

```sh
(cd ../nuo-ext-web && python3 ../nuo-server-local/scripts/plugin.py build)
NUO_TEST_WEB_PACKAGE="$PWD/../nuo-ext-web/dist/web" cargo nextest run --locked -p nuo-server --test e2e --run-ignored only -E 'test(schedules::web::)'
```

The [public-source trial](../../how-to/scout-field-trial.md) is an opt-in
manual exercise. Keep it separate from automated verification.

---

## 5. Wire Integration Test

`scripts/check_wire.py` starts a private daemon in a temporary `NUO_HOME` with
`--port 0 --grace 1`, asserts that discovery stays inside the test directory and
carries protocol 54 plus an authenticated test token, and then runs either the
dependency-free Node 22+ peer (`tests/daemon-smoke.mjs`) or a consumer command
from the caller's directory:

```sh
cargo build --locked --bin nuo-server
python3 scripts/check_wire.py

# Run the CLI assertions from a sibling nuo-cli checkout
(cd ../nuo-cli-local && cargo build --locked --bin nuo)
python3 scripts/check_wire.py --peer python3 ../nuo-cli-local/scripts/check_wire.py
```

The CLI peer checks local and authenticated remote `nuo status --json`, protocol
agreement, endpoint disclosure and token redaction.

---

## 6. Connection State Regression Tests

Run `cargo test --locked -p nuo-persistence --lib` to exercise concurrent edits
through separate handles, spend isolation across databases, rejected writes to
corrupt records and preservation of retired files in temporary directories.
Rename tests cover pending spend, case changes and a SQLite trigger that rejects
the second write to verify that both records roll back.

---

## 7. Release Checks

Run from the primary checkout with `../nuo-cli` on `main`. Check the branch
in each checkout before building. For the linked development tests,
`NUO_CLI_ROOT` points to `../nuo-cli-local`.

```sh
(
  set -e
  python3 scripts/check_architecture.py
  (cd ../nuo-cli && cargo build --locked --release --bin nuo)
  export NUO_TEST_BIN="$PWD/../nuo-cli/target/release/nuo"
  cargo build --locked --release --bin nuo-server
  export NUO_TEST_SERVER_BIN="$PWD/target/release/nuo-server"
  bash tests/author.sh "$NUO_TEST_SERVER_BIN"
  python3 -B tests/activation.py "$NUO_TEST_SERVER_BIN"
  python3 tests/qualification.py --workers 6 --rounds 300
  python3 -B tests/recovery.py
)
```

---

## 8. Service Install from a Checkout (Linux)

These commands affect the real user service. Read the
[maintenance and rollback procedure](../../../deploy/README.md) first. They are not
a sandbox; use the dev sandbox above for development and verification.

```bash
./scripts/dev/build-and-install.sh            # dev_fast profile (default)
./scripts/dev/build-and-install.sh --release  # shipping profile
./scripts/dev/build-and-install.sh --no-build
./scripts/dev/uninstall.sh
```

The default `dev_fast` profile is incremental, parallel, and LTO-free while
staying optimized; pass `--release` for the shipping profile (thin LTO,
stripped symbols). Copy `.cargo/config.toml.example` to `.cargo/config.toml`
(git-ignored) to enable `mold` for faster local linking, and avoid enabling
`sccache` alongside incremental dev builds.

Build metadata (git sha, dirty flag, build time) is stamped by `build.rs`,
which reruns only when the commit (`HEAD`/ref/`packed-refs`) or the package and
workspace crate sources change. It never watches `.git/index` and runs git with
`GIT_OPTIONAL_LOCKS=0`. Run
`./scripts/dev/check-build-cache.sh --profile dev_fast --bin nuo-server` to
verify there are no phantom rebuilds.

The script owns only this repository's binary and user service; plugin
management and other clients install through their own repositories. Both the
installer and uninstaller refuse to run while `NUO_HOME` is set.

---

## 9. Linked development worktree

Follow the [checkout guide](../../../README.md#linked-development-checkout).
Use `nuo-server-local` on branch `local` for changes involving sibling libraries.
Run `python3 scripts/dev.py doctor` before testing. Both environments fetch Netune from GitHub.

## Cross-repository plugin verification

For changes to server packages, the shared view contract or role schema 5, test against matching `nuo-lib` and `nuo-agent` checkouts. Use the linked server and CLI worktrees beside the libraries.

Run the following in `nuo-server-local` with the `nuo-ext-*` repositories in the same workspace.

```sh
cargo test --locked --lib -p nuo-plugin-host -p nuo-server
cargo test --locked -p nuo-plugin-host --test role_migration
cargo build --locked --bin nuo-server
export NUO_TEST_SERVER_BIN="$PWD/target/debug/nuo-server"
for role in developer operator philosophist
do
    (cd "../nuo-ext-$role" && python3 ../nuo-server-local/scripts/plugin.py test)
done
python3 scripts/check_wire.py
(cd ../nuo-cli-local && cargo test --locked --workspace)
```

## Cross-repository retrieval verification

Use the linked `nuo-server-local` checkout alongside `nuo-lib`, `nuo-agent`,
`nuo-ext-philosophy-corpus` and `nuo-ext-philosophist`. Set `NUO_LIB` for the
corpus build to a matching SDK 0.0.1 checkout. Keep local lockfile changes
unstaged.

```sh
cargo build --locked --bin nuo-server
export NUO_TEST_SERVER_BIN="$PWD/target/debug/nuo-server"
(cd ../nuo-ext-philosophy-corpus && python3 ../nuo-server-local/scripts/plugin.py test)
(cd ../nuo-ext-philosophist && python3 ../nuo-server-local/scripts/plugin.py test)
export NUO_TEST_CORPUS_BIN="$PWD/../nuo-ext-philosophy-corpus/dist/philosophy-corpus/bin/nuo-tool-philosophy-corpus"
cargo test --locked --lib test_philosophist
```

The assembly test uses the supplied binary in a disposable home. Without the variable it uses a hermetic stdio fixture. The provider projection test lives in the agent suite and uses an offline provider.

### Tool UI recommendations

Build the Web package with the local SDK and point the native mount test at its staged server directory. The test runs under a temporary home, checks both recommended IDs on search and verifies that the URL reader has no recommendation. No network query is issued.

```sh
NUO_TEST_WEB_PACKAGE="$PWD/../nuo-ext-web/dist/web" \
  cargo test --locked -p nuo-plugin-host \
  --test native_stdio -- --ignored --exact web_recommendations
```

Run the Web repository's `cargo test --locked --test extensions` separately to verify the companion artifacts against the search projection. Install them from the Web checkout with the client commands documented there.

## Linked development checkout

Keep machine-specific paths in `.cargo/config.toml` in the linked
worktree. The shared `.cargo/local.toml.example` is a setup template.
When upgrading, preserve any edits to the old template in the ignored
copy before pulling. Check `git check-ignore -v .cargo/config.toml`
and review `git diff --cached -- .cargo Cargo.lock` before promoting changes
to `main`.
