# Testing `nuo-server`

Use the smallest test that reproduces the behavior. Keep implementation checks beside the code under `#[cfg(test)]`. Use one `tests/integration/main.rs` entry per package for public API interactions. Put real process scenarios under `tests/e2e/main.rs` in packages that ship binaries. Keep helpers local until multiple suites actually share them.

The [integration suite](../../tests/integration/main.rs) stages packages in temporary directories and uses the real loader. The [E2E suite](../../tests/e2e/main.rs) launches the daemon and CLI with a private home and a local model stub. The nextest setup script builds both binaries. Only this layer needs a sibling CLI checkout.
The model-routing integration process owns catalog replacement tests.
The shared [provider helpers](../../tests/fixtures/providers.rs) compile only into unit tests.

## Local checks

Install `cargo-nextest` and run from this repository. The [profiles](../../.config/nextest.toml) isolate each test in a separate process, bound its runtime and disable retries. A test must pass alone, without relying on another test's initialization. Use disposable storage and private endpoints. Keep user credentials and live services out of automated runs.

```sh
cargo nextest run --locked --workspace --profile unit
cargo nextest run --locked --workspace --profile integration
cargo nextest run --locked --workspace --profile e2e
cargo test --locked --workspace --doc
```

Build external prerequisites before starting a suite. Test functions must not invoke Cargo. Document the command for every gated test and keep its invocation in the owning workflow.

## Plugin validation

Unit tests parse provider declarations without compiled guests. The default integration run checks directory replacement, declarative loading and missing-module rejection. CI also runs the following checks against compiled local guests. Every WASM package must start with pending admission. The offline hook probe uses the diagnostic sandbox.

```sh
rustup target add wasm32-unknown-unknown
bash tests/fixtures/providers/build-wasm.sh
cargo nextest run --locked --workspace --run-ignored only -E 'binary(integration) | test(regression_guests_open_in_server_sandbox)'
```

The optional sibling checks use actual plugin distributions. Build them in their own repositories first.

```sh
(cd ../providers/qoder && python3 ../../nuo-lib/scripts/plugin.py build)
NUO_TEST_PROVIDER_PACKAGE="$PWD/../providers/qoder/dist/qoder" cargo test --locked -p nuo-plugin-host --lib source_guests_open_in_server_sandbox -- --ignored
(cd ../tools/filesystem && python3 ../../nuo-lib/scripts/plugin.py build)
NUO_TEST_FILESYSTEM_PACKAGE="$PWD/../tools/filesystem/dist/filesystem" cargo test --locked -p nuo-plugin-host --test native_stdio -- --ignored --exact native_stdio
```

The native test owns its private child process. Run the parent only.

## Release checks

```sh
python3 scripts/check_architecture.py
cargo build --locked --release --manifest-path ../nuo-cli/Cargo.toml --bin nuo
cargo build --locked --release --bin nuo-server
bash tests/author.sh target/release/nuo-server
bash tests/upgrade.sh
python3 tests/qualification.py --workers 6 --rounds 300
python3 -B tests/recovery.py
```

## Connection state regression tests

Run `cargo test --locked -p nuo-persistence --lib` to exercise concurrent edits
through separate handles, spend isolation across databases, rejected writes
to corrupt records and preservation of retired files in temporary directories.
Rename tests cover pending spend, case changes and a SQLite trigger that
rejects the second write to verify that both records roll back.
