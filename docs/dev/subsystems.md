# Server package boundaries

The workspace root is the application package. Run `cargo run -- run` here.
Use `--workspace` for whole-repository checks. The CI dependency check verifies
package placement, permitted dependency edges, application imports and production features.

| Owner | Responsibility |
| --- | --- |
| `src/cli.rs`, `src/commands/` | Process options and plugin commands |
| `src/daemon/`, `src/activation.rs` | Supervisor, storage initialization and maintenance, service restart and shutdown |
| `src/composition/` | Assemble agents, providers, permissions and execution capabilities |
| `src/storage.rs` | Bind one writer to the server after successful initialization |
| `src/jobs/` | Run background processes, timers and services and deliver their outcomes |
| `src/workspace/` | Resolve workspace context and roots, execute changes and journal effects |
| `src/security/` | Evaluate workspace and asset admission, enforce permission scopes |
| `src/memory/` | Retrieve history, rank dialogue memories and decide retention |
| `src/providers/` | Maintain per-server connection recency, quota cache and provider proxy |
| `src/integrations/` | Adapt command hooks and MCP servers |
| `src/hosting/` | Host live threads, coordinate persistence, build authoritative snapshots and run drivers |
| `src/transport/` | Bind connections and subscriptions to the application |
| `crates/nuo-sessions` | Derive activity, idle eligibility and reconnect state from events |
| `crates/nuo-wire-server` | TCP classification, authentication, framing, connection accounting, health and discovery |
| `crates/nuo-plugin-host` | Discover, admit, install and execute plugin packages and resolve role manifests |
| `crates/nuo-model-routing` | Derive routes from persisted connections, resolve credentials, synchronize catalogs and project picker state |
| `crates/nuo-trust` | Evaluate content-bound decisions from supplied records, digests and time without I/O or dependencies |
| `crates/nuo-persistence` | Persist configuration, trust records, usage and durable threads |

Session state has only a protocol dependency. The Wire library cannot call the
registry. The application connects them. A reconnect asks the registry for a
fresh snapshot without calling through the listener.

Project scaffolding belongs to `nuo init`. The daemon reads workspace
instructions through the trust gate. Plugin scaffolding stays under
`nuo-server plugin init`. Supervisor registration and lifecycle belong to
the deployment scripts under `scripts/dev/` and the OS supervisor.

See [local verification](guides/local-verification.md) for fixture ownership and process tests.
