# Architecture Overview

`nuo-server` hosts the daemon, runtime composition, plugin management and persistence.

## Repository Boundary

- **`nuo-lib`** provides Wire contracts, host primitives and plugin SDKs.
- **`nuo-agent`** supplies execution and authorization gates.
- **`nuo-model-wire`** supplies model adapters and transport. **`nuo-model-routing`** owns connection configuration, credential storage and catalog discovery.
- **`nuo-server`** owns the runtime binary, session hosting, `nuo-persistence`, activation and owner IPC commands. Deployment scripts own supervisor unit installation and upgrades.
- **`nuo-cli`** owns its terminal connection, monitoring, diagnostics and reconnect policy.
- **`nuo-desktop`** runs an in-process engine or connects over Wire using its own background task.
- Each provider, native tool package and role has its own repository. The server installs packages through its public control plane.

## Entity Tiers

1. **Client tier** — terminal, desktop, or automation clients connecting over
   local IPC or WebSocket/HTTP.
2. **Server tier** — one `nuo-server` process per instance, hosting thread
   drivers, provider connections, MCP clients, plugin lifecycle, and shutdown.
3. **Thread tier** — durable conversation state owned by `nuo-persistence`,
   with append-only history and rebuildable SQLite projections.

## Boundaries That Matter

- **Wire boundary**: clients require Wire 50. Product versions are diagnostic metadata.
  Each subscription owns one event forwarder and a human availability guard.
- **Composition** lives in the root package. The daemon owns process lifetime
  and injects the concrete provider and tool implementations. Session hosting
  owns durable snapshots and subscriptions. Clients handle clipboard events.
- **Session state** lives in `nuo-sessions`. The monitor folds activity and
  decides when the quiet period has elapsed. The host checks attachment and
  durability before suspending an idle session.
- **Wire** connection admission, framing, health checks and discovery live in
  `nuo-wire-server`. The application binds requests to hosted threads.
- **Security**: the server verifies project content against stored grants and supplies its tool policy to the synchronous gates in `nuo-authorization`.
- **Workspace ownership**: workspaces are co-located with `nuo-server`. The server is the sole authority over workspace paths, project asset discovery (`.nuo/skills/`, `.nuo/mcp.json`, rules, hooks), and trust attestation. Any client-supplied workspace path must be an absolute directory path on the server; omitted paths create unbound sessions rather than guessing the daemon's working directory.
- **Persistence**: durable thread state and projections are owned by
  `nuo-persistence`; the server never duplicates storage logic.
- **Plugins**: `nuo_plugin_host` owns package validation, digesting, admission,
  installation, provider hook bridging, role loading, and authoring. The server
  only dispatches CLI verbs into it.

## Transport and Lifecycle

- The default local endpoint is a Unix domain socket (or named pipe); TCP/WebSocket
  is optional and can be bound explicitly or through socket activation.
- Linux supervisors use `nuo-server.socket` / `nuo-server.service`, rendered from
  the static templates under `deploy/systemd/` by the deployment scripts with the
  installed executable path.
- A foreground process is always valid; `nuo-server` never forks or daemonizes.

## Storage and policy boundaries

The daemon initializes storage, schedules maintenance and selects services for
restart. Hosting uses the thread catalog for asynchronous reads. Persistence
owns SQLite, serialization and atomic updates. A failed binding lookup or
malformed role snapshot must surface as an error during resume.

The plugin host resolves a role when it is selected. Reset and child creation
inherit the stored manifest without consulting the current plugin installation.
The server and plugin host use the same `nuo-trust` decisions. The server
resolves additional directories on both startup and trust changes without
writing project settings into the user's global configuration.

Role memory uses a scoped transaction. Persistence supplies candidate records,
full-text relevance and atomic writes. Server policy determines salience,
retention, reinforcement and eviction. Recording and eviction commit together.

## Instance ownership

The listener starts before migrations. Services created at that point share
a write-once `ServerStorage` slot. A lookup before installation returns an
error without opening a database. Health snapshots omit unavailable metrics.
The daemon installs the writer after migration succeeds and uses that same
writer for projection recovery, task restart, maintenance and shutdown.

The persistence owner registry coordinates concurrent opens by canonical
database path. Handles for the same live owner share spend and deletion state.
Projection lanes use the database path and thread ID together. The remote
quota cache belongs to the server and is shared by its sessions.

The server still selects configuration, credentials and installed plugin
directories from the process environment. Independent installation profiles
run in separate processes.

## Connection state

SQLite keys `state:route_settings` and `state:connection_usage` are authoritative.
A missing key starts empty. An unreadable record blocks edits and an unreadable
usage ledger blocks budget checks. Discovery and picker ordering may use
temporary defaults. Route edits serialize per database owner. Session activation
updates the owner's current usage directly. Connection renames move pending
spend and preferences together in one SQLite transaction, including changes
to name casing. Credential and configuration files are outside this transaction.
The host attempts to restore them if a later rename step fails. Retired JSON
files and catalog caches are never imported into these records.

## Related Documentation

- [Wire Protocol Reference](../reference/wire-protocol.md)
- [Security Model](security-model.md)
- [Subsystem Boundaries](../dev/subsystems.md)
- [Architectural Decision Records](../adr/README.md)
