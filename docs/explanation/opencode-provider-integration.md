# OpenCode Provider Integration

OpenCode surfaces ship as independent extensions such as `nuo-ext-opencode-go` (package ID `opencode-go`).

## Package Responsibilities

Each package declares its manifest (`provider.toml`) plus any sandboxed WASM
hooks. The manifest owns:

- root URL and default wire protocol,
- model catalog source and shape,
- authentication metadata (API-key environment fallback or declarative OAuth),
- model baselines and pricing declarations,
- optional transport profile and hook permissions.

The server's `nuo_plugin_host` loads the package, verifies its digest, enforces
Admission, and bridges hooks into the provider pipeline. `nuo_model_wire::adapters`
handles the wire codecs; `nuo_model_routing::routing` materializes routes from connection
state.

## Installation

Run this example from `runnuo/workspace/nuo-server-local/` with `NUO_LIB` set to a [nuo-lib checkout with SDK 0.0.1](../dev/internals/plugins.md).

```bash
(cd ../nuo-ext-opencode-go && python3 ../nuo-server-local/scripts/plugin.py build)
nuo-server plugin install ../nuo-ext-opencode-go/dist/opencode-go
nuo-server plugin approve provider opencode-go
```

Declarative-only packages need no WASM module; packages with hooks run inside the
`nuo_plugin_host::wasm` sandbox with explicit domain/state permissions.

## Related

- [Provider Plugins](../how-to/provider-plugins.md)
- [Connect a Model Provider](../how-to/connect-a-provider.md)
