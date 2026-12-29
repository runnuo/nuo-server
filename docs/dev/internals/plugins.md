# Independent server plugin repositories

The Server owns package builds and verification. CLI and Desktop own their local presentation extensions. See [ADR-0030](https://github.com/runnuo/nuo-lib/blob/main/docs/adr/0030-server-and-client-plugins.md).

Check out each extension at `../nuo-ext-<name>/` relative to
`nuo-server-local/`. Each repository owns its release cadence, dependencies and tests.
The repository name stays stable when contributions change. The manifest ID
names the staged package directory. For example, `nuo-ext-web` builds the
Rust binary `nuo-tool-web` and stages `dist/web/`.

Use the build instructions below for `provider.toml`, `tool.toml`, standalone
`agent.toml` and legacy `role.toml` sources. For standalone `plugin.toml` v1
workflows follow the [orchestration guide](../../how-to/apps.md).
Use `nuo-server plugin init nuo-ext-demo --kind extension --id demo` for a
schema 2 distribution. It groups ordinary packages by ID in `agents/`,
`providers/`, `tools/` and `workflows/`. The host projects declared member
permissions, validates external dependencies and stages one immutable copy.
See the [provides contract](https://github.com/runnuo/nuo-lib/blob/main/docs/reference/extension-provides.md).

Before packing, check the [shared metadata contract](https://github.com/runnuo/nuo-lib/blob/main/docs/reference/extension-metadata.md). Every package declares schema_version, id, name, version and description at the top level. Run `nuo-server plugin check DIR` to inspect the published metadata and digest.

For a marketplace icon, maintain `icon.png` and its `metainfo.toml` declaration in the extension’s Hub distribution repository. The optional `icon` field in a runtime manifest adds the file to the installed package and changes its digest. See the [extension icon contract](https://github.com/runnuo/nuo-lib/blob/main/docs/reference/extension-metadata.md#extension-icons) and [Hub submission checks](https://github.com/runnuo-hub/hub#listing-icon).

## Native tool execution snapshots

The plugin host copies each admitted tool into a new private directory
under the server cache before starting its process. This keeps running
tools independent of subsequent installations. The server checks the copied
digest and rechecks admission before dispatch. The cache must support
execution and have room for all live copies. A managed Desktop host uses
`$NUO_HOME/nuo-server/cache`. Keep this directory available while the server
runs. If a tool is missing, inspect the server log for the tool ID, cache
path and I/O error before changing any grants.

## Local development

Select an SDK checkout matching the versions in the extension's Cargo.toml
and Cargo.lock. Pass it as NUO_LIB on every configure, build or test call.
Different extensions can require different SDK versions. Run in the extension
repository with a built server.

```sh
export NUO_SERVER_ROOT="$PWD/../nuo-server-local"
export NUO_LIB=/path/to/nuo-lib
export NUO_TEST_SERVER_BIN="$NUO_SERVER_ROOT/target/debug/nuo-server"
python3 "$NUO_SERVER_ROOT/scripts/plugin.py" test
```

Python 3.11+ is required. Rust plugins pin a toolchain and commit a lockfile. WASM hooks also require the `wasm32-unknown-unknown` target and Node.js 22+. Declarative providers and roles require neither compiler.

- `configure` generates an ignored `.cargo/config.toml` with path overrides for the SDK crates declared by the package. This permits locked builds before registry publication. Run again after moving either checkout. Custom configurations are never overwritten.
- `build` stages the manifest and runtime assets in `dist/<id>`. It does not install or approve the package.
- `test` additionally runs Rust tests, offline hook cases or a stdio v2 handshake, and checks the package before and after a server pack round trip in an isolated home. Use trusted source code since this runs native build scripts, binaries and tests.

Provider Rust sources live directly in `src/`. Each guest exports hooks with `export_provider!`. The JavaScript harness supplies mock HTTP responses, a fixed clock and deterministic randomness. It never requires provider credentials. Native tools declare available calls in `tool.toml` and maintain the detailed descriptors in `src/descriptors.json`. Roles select packages in `dependencies.tools` and individual calls in `capabilities.tools`.

CI pins the server's reusable validation workflow and the source revisions it checks out. Publish those revisions before enabling a plugin repository's remote CI. The generated Cargo overrides, build products, plugin installations and credentials stay out of Git.
