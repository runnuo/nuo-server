# Local Verification (`nuo-server`)

How to run, isolate, and verify `nuo-server` from a source checkout: the inner
loop, the dev sandbox, the test tiers, plugin validation, the Wire fixture,
release checks, and the local netune worktree.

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
cargo run --locked --manifest-path ../nuo-cli/Cargo.toml --bin nuo -- status --check --json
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

The [integration suite](../../tests/integration/main.rs) stages packages in
temporary directories and uses the real loader. The
[E2E suite](../../tests/e2e/main.rs) launches the daemon and CLI with a private
home and a local model stub. The nextest setup script builds both binaries. Only
this layer needs a sibling CLI checkout. The model-routing integration process
owns catalog replacement tests. The shared
[provider helpers](../../tests/fixtures/providers.rs) compile only into unit
tests.

Install `cargo-nextest` and run from this repository. The
[profiles](../../.config/nextest.toml) isolate each test in a separate process,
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
own repositories first.

```sh
(cd ../providers/google-antigravity && python3 ../../nuo-lib/scripts/plugin.py build)
NUO_TEST_PROVIDER_PACKAGE="$PWD/../providers/google-antigravity/dist/google-antigravity" cargo test --locked -p nuo-plugin-host --lib source_guests_open_in_server_sandbox -- --ignored
(cd ../tools/filesystem && python3 ../../nuo-lib/scripts/plugin.py build)
NUO_TEST_FILESYSTEM_PACKAGE="$PWD/../tools/filesystem/dist/filesystem" cargo test --locked -p nuo-plugin-host --test native_stdio -- --ignored --exact native_stdio
```

The native test owns its private child process. Run the parent only.

---

## 5. Wire Integration Test

`scripts/check_wire.py` starts a private daemon in a temporary `NUO_HOME` with
`--port 0 --grace 1`, asserts that discovery stays inside the test directory and
carries protocol 50 plus an authenticated test token, and then runs either the
dependency-free Node 22+ peer (`tests/daemon-smoke.mjs`) or a consumer command
from the caller's directory:

```sh
cargo build --locked --bin nuo-server
python3 scripts/check_wire.py

# Run the CLI assertions from a sibling nuo-cli checkout
(cd ../nuo-cli && cargo build --locked --bin nuo)
python3 scripts/check_wire.py --peer python3 ../nuo-cli/scripts/check_wire.py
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

```sh
python3 scripts/check_architecture.py
cargo build --locked --release --manifest-path ../nuo-cli/Cargo.toml --bin nuo
cargo build --locked --release --bin nuo-server
bash tests/author.sh target/release/nuo-server
bash tests/upgrade.sh
python3 tests/qualification.py --workers 6 --rounds 300
python3 -B tests/recovery.py
```

---

## 8. Service Install from a Checkout (Linux)

These commands affect the real user service. Read the
[maintenance and rollback procedure](../../deploy/README.md) first. They are not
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

## 9. Local netune Worktree

This section defines how to develop and integrate Nuo against a local sibling
**netune** checkout without weakening the canonical build.

netune is the owned network substrate every outbound surface runs on: provider
egress, the control plane, web tools, MCP, and remote skills. It is consumed
from a pinned GitHub tag, never from crates.io, because the registry `0.1.x`
line is yanked and `0.0.1` is a stale stub (root `Cargo.toml`,
`[workspace.dependencies]`). The dual-worktree scheme below is the same one the
Tessera and Terse repositories use for their `optics` substrate, adapted to a
pure-Rust dependency: a linked `dev` worktree carries an untracked `[patch]`,
the primary `main` worktree owns the canonical `Cargo.lock`, and a read-only
pre-commit hook keeps the two apart.

### 9.1 Architecture and invariants

| Concern | Primary worktree (`main`) | Development worktree (`dev`) |
| :--- | :--- | :--- |
| Directory | `../nuo-server/` | `../nuo-server-dev/` |
| Branch | `main` | `dev` |
| `Cargo.toml` | Identical; netune pinned to a Git tag | Identical |
| `Cargo.lock` | Canonical, committed | Rewritten locally with path entries; never committed |
| Cargo config | `.cargo/config.toml` absent | Copied from [`.cargo/local-siblings.toml`](../../.cargo/local-siblings.toml) |
| netune resolution | Pinned tag + `Cargo.lock` commit | `../netune/crates/netune` working copy |
| Target cache | Primary `target/` | Worktree-local `target/` |

1. **The patch lives in an untracked file.** `.cargo/config.toml` is ignored by
   `/.cargo/*` and is refused by `.githooks/pre-commit` even if it is forced into
   the index. The committed artifact is the template, so the override is
   reviewable without ever being active in CI.
2. **The primary `main` worktree owns the canonical `Cargo.lock`.** A local
   `[patch]` makes Cargo rewrite the lockfile with path entries. That drift is
   an expected, isolated trade-off of `dev`; `[INV-WS-01]` skips in that mode
   after naming it, and every CI run and the primary worktree still enforce it.
3. **Identical manifests.** `main` and `dev` never diverge on `Cargo.toml`. The
   tag pin and the local override are never expressed in the same file.
4. **netune upstream first.** `main` depends only on an immutable, publicly
   tagged netune release. Every commit on `main` must pass
   `cargo metadata --locked`.
5. **Target isolation.** Each worktree has its own `target/` by construction. Do
   not share `CARGO_TARGET_DIR` between canonical and local builds.

### 9.2 Workspace setup

```text
projects/
├── nuo-server/      # primary worktree on main (canonical, pinned tag)
├── nuo-server-dev/  # linked worktree on dev (local netune checkout)
└── netune/          # sibling netune checkout
```

1. **Create the linked worktree** from `projects/nuo-server/`:

   ```bash
   git worktree add -b dev ../nuo-server-dev main
   ```

2. **Enable the local override and the hook** inside `projects/nuo-server-dev/`:

   ```bash
   cd ../nuo-server-dev
   cp .cargo/local-siblings.toml .cargo/config.toml
   git config core.hooksPath .githooks
   ```

   `core.hooksPath` is repository configuration, so setting it once from either
   worktree covers both.

3. **Resolve the local checkout**:

   ```bash
   cargo tree -i netune     # must print ../netune/crates/netune
   cargo check --workspace
   ```

   When `../netune` has moved past the tag pinned in `Cargo.toml`, refresh the
   local resolution first:

   ```bash
   cargo update -p netune -p netune-trace
   ```

   Leave the resulting `Cargo.lock` change unstaged.

### 9.3 Daily development

```bash
# Rust work against the local netune checkout
cargo check --workspace
cargo nextest run --workspace --profile unit
cargo nextest run --workspace --profile integration

# Read a failed provider attempt's netune diagnosis from the CLI binary
DEEPSEEK_API_KEY="sk-..." cargo run --locked --manifest-path ../nuo-cli/Cargo.toml --bin nuo -- --headless -p "Say hello"
```

Because Cargo rewrites the lockfile under `[patch]`, `git status` in
`nuo-server-dev` normally shows `M Cargo.lock`. Leave it unstaged; if it is
staged by mistake, `.githooks/pre-commit` refuses the commit and prints the
`git restore --staged` command. Do not run `cargo update --workspace` here: it
would drift every dependency, not only netune.

`[INV-WS-01]` prints a one-line notice and returns in this worktree. That is not
a hole in the gate: CI has no `.cargo/config.toml` and no sibling checkout, so
the canonical lockfile is still verified on every run.

### 9.4 Manual verification before a release

The layered tiers pin the transport contracts that can be asserted in-process.
They cannot pin what the substrate looks like on the wire, so a netune change
that reaches an app-visible behavior needs one manual pass. What each layer
already proves automatically:

| Contract | Mechanically pinned by |
| :--- | :--- |
| Trace schema and event kinds | `../nuo-lib/crates/nuo-model-wire/src` transport tests (`TRACE_SCHEMA_VERSION`, `EventKind`) |
| Diagnostic code, phase, retry verdict | `../nuo-lib/crates/nuo-model-wire/src/error.rs`, `client/tests.rs` |
| Preset names, ALPN offer, HTTP/1.1 pairing | `providers/google-antigravity/src` |
| Shared client budgets (head, body idle, gzip, keepalive) | `../nuo-lib/crates/nuo-model-wire/src/transport` |
| WebSocket session liveness and bearer auth | `../nuo-cli/src/transport/tests.rs` |

What remains manual, and how to check it:

1. **Transport diagnostics in the app.** Force a failure (wrong key, unroutable
   host, proxy that accepts TCP and stalls) and confirm the transcript shows a
   stable `[NET-E-…]` code beside the message, and that `/trace` still renders
   the latency waterfall with its DNS/TCP/TLS segments.
2. **Streaming behavior on a real provider.** A non-streaming answer must not be
   cut by the head bound, and a streaming turn must survive an idle gap shorter
   than the body-idle bound.
3. **Wire identity for profile-driven channels.** The Antigravity lanes are the
   only surfaces whose value depends on byte-level shape. Capture them through a
   transparent relay (CONNECT proxy, locally trusted CA, live upstream
   forwarding) and compare against the recorded JA3/JA4, ALPN, and header
   identity in [`docs/reference/openapi/antigravity.yml`](../reference/openapi/antigravity.yml).
4. **Reachability transitions.** Switch networks or toggle a VPN mid-session; a
   retry after a connection-level failure must evict stranded sockets instead of
   waiting for the body-idle bound.
5. **Quota and usage surfaces.** `/quotas` and `/usage` drive real control-plane
   calls through the same client; a transport change that breaks them is
   invisible to the hermetic tiers.

Record the manual pass in the `CHANGELOG.md` entry for the dependency bump: name
the surface, the method, and the date. A bump whose entry says only "aligned"
does not tell the next reader what was verified.

### 9.5 Promoting a netune release to `main`

1. Tag and push the release in `../netune`.
2. In the primary `../nuo-server` worktree (no `.cargo/config.toml`), bump the
   tag in `[workspace.dependencies]` and regenerate the canonical lockfile:

   ```bash
   cargo update -p netune -p netune-trace
   cargo metadata --locked --format-version 1 >/dev/null
   ```

3. Update the pinned-version commentary in `Cargo.toml` and the `CHANGELOG.md`
   entry, including the manual verification from §9.4.
4. Run the release checklist in
   [Release & Versioning](release-and-versioning.md).
5. Reset `nuo-server-dev` onto `main` once the bump lands:

   ```bash
   cd ../nuo-server-dev
   git restore Cargo.lock
   git reset --hard main
   cargo check --workspace
   ```

### 9.6 Pre-commit hook

[`.githooks/pre-commit`](../../.githooks/pre-commit) is strictly read-only; it
never unstages files or mutates the index:

- always refuses a staged `.cargo/config.toml`;
- in local-patch mode (`.cargo/config.toml` declares an active `[patch.*]`
  table), refuses staged `Cargo.lock` changes and release-shaped version bumps
  in `Cargo.toml`;
- in canonical mode, validates `cargo metadata --locked` whenever any
  `Cargo.toml` or `Cargo.lock` is staged.

Disable it with `git config --unset core.hooksPath` if a different hook manager
owns the repository, but keep the CI gate: the hook is feedback, not the
boundary.

### 9.7 Troubleshooting

| Symptom | Cause | Fix |
| :--- | :--- | :--- |
| `patch for netune ... was not used in the crate graph` | The local checkout's version no longer satisfies a manifest requirement | Run `cargo update -p netune -p netune-trace` in `nuo-server-dev` |
| `cargo metadata --locked` fails in `main` | The lockfile was regenerated in a patched worktree and promoted | Regenerate it in `main` and commit that file |
| `[INV-WS-01]` fails in CI | A patched lockfile or a `path = "../"` dependency was committed | Remove the override and pin the upstream tag |
| A netune subcrate resolves from the tag while `netune` is local | The workspace depends on that subcrate directly and the template omits it | Extend `.cargo/local-siblings.toml`; `[INV-WS-02]` fails until then |

### 9.8 Related

- [Release & Versioning](release-and-versioning.md): dependency clusters, tag
  playbooks, and the pre-release checklist.

## Cross-repository plugin verification

For changes to server packages, the shared view contract or role schema 5, test against matching `nuo-lib` and `nuo-agent` checkouts. Use disposable copies of the server and CLI beside the libraries. Cargo updates the copies' lockfiles for path overrides. Keep published lockfiles pinned to release tags.

Run the following in the server copy with the role sources in the adjacent `roles` directory.

```sh
cargo test --config scripts/dev/nuo-siblings.toml --lib -p nuo-plugin-host -p nuo-server
cargo test --config scripts/dev/nuo-siblings.toml -p nuo-plugin-host --test role_migration
cargo build --config scripts/dev/nuo-siblings.toml --bin nuo-server
export NUO_TEST_SERVER_BIN="$PWD/target/debug/nuo-server"
for role in developer operator philosophist
do
    (cd "../roles/$role" && python3 ../../nuo-lib/scripts/plugin.py test)
done
python3 scripts/check_wire.py
(cd ../nuo-cli && cargo test --config scripts/dev/nuo-siblings.toml --workspace)
```

## Cross-repository retrieval verification

During development before the matching SDK and agent tags are published, use adjacent `nuo-lib`, `nuo-agent`, `nuo-server`, `tools/philosophy-corpus` and `roles/philosophist` checkouts. Run from an isolated server worktree. Cargo updates its local lockfile for path overrides. Keep release lockfiles pinned to published versions.

```sh
cargo build --config scripts/dev/nuo-siblings.toml --bin nuo-server
export NUO_TEST_SERVER_BIN="$PWD/target/debug/nuo-server"
(cd ../tools/philosophy-corpus && python3 ../../nuo-lib/scripts/plugin.py test)
(cd ../roles/philosophist && python3 ../../nuo-lib/scripts/plugin.py test)
export NUO_TEST_CORPUS_BIN="$PWD/../tools/philosophy-corpus/dist/philosophy-corpus/bin/nuo-tool-philosophy-corpus"
cargo test --config scripts/dev/nuo-siblings.toml --lib test_philosophist
```

The assembly test uses the supplied binary in a disposable home. Without the variable it uses a hermetic stdio fixture. The provider projection test lives in the agent suite and uses an offline provider.

### Tool UI recommendations

Build the Web package with the local SDK and point the native mount test at its staged server directory. The test runs under a temporary home, checks both recommended IDs on search and verifies that the URL reader has no recommendation. No network query is issued.

```sh
NUO_TEST_WEB_PACKAGE="$PWD/../tools/web/dist/web" \
  cargo test --config scripts/dev/nuo-siblings.toml -p nuo-plugin-host \
  --test native_stdio -- --ignored --exact web_recommendations
```

Run the Web repository's `cargo test --locked --test extensions` separately to verify the companion artifacts against the search projection. Install them from the Web checkout with the client commands documented there.
