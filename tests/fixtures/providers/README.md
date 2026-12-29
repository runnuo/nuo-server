# Provider test fixtures

Unit tests only parse and validate manifests. Integration tests assemble plugins
in a temporary directory, compute digests with the production loader, and verify
admission rules. Regular builds do not scan this directory.

Run the following commands from the server root to verify real WASM modules.

```sh
rustup target add wasm32-unknown-unknown
bash tests/fixtures/providers/build-wasm.sh
cargo nextest run --locked --workspace --run-ignored only -E 'binary(integration) | test(regression_guests_open_in_server_sandbox)'
```

Build artifacts are written to `target/fixture-wasm/`. Missing declared modules
cause tests to fail. Each production plugin is maintained in its own
`nuo-ext-<name>` repository.
