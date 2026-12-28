# Nuo Server (傩)

[English](README.md) | [简体中文](README-zh.md)

> The project name **Nuo** derives from the Chinese Pinyin for **傩** (*Nuó*), a traditional ritual for communing with the divine. Nuo draws its inspiration from using different masks to embody different identities when communicating with intelligence.

**Nuo Server** owns the daemon, runtime composition, persistence, plugin host and service lifecycle. [`nuo-lib`](https://github.com/runnuo/nuo-lib) provides SDKs, host primitives and Wire contracts. Server composes `nuo-agent` with `nuo-model-wire` adapters from `nuo-lib`.

## Ecosystem Repositories

- [Nuo](https://github.com/runnuo) brings together the desktop app, terminal client, server and libraries.
- **nuo-agent** — sibling checkout for execution and authorization gates.
- **[nuo-lib](https://github.com/runnuo/nuo-lib)**: shared Rust libraries.
- **[nuo-server](https://github.com/runnuo/nuo-server)** (this repo): headless daemon host.
- **[nuo-cli](https://github.com/runnuo/nuo-cli)**: standalone terminal client (CLI + TUI).
- **[nuo-desktop](https://github.com/runnuo/nuo-desktop)**: native desktop host.
- Each server plugin owns its repository under `nuo-provider-<id>`, `nuo-tool-<id>`, `nuo-role-<id>`.

## What This Repository Owns

- `nuo-server` foreground daemon binary and CLI dispatch (`run`, `plugin ...`).
- **nuo-model-routing** — server crate for credential storage, OAuth, catalog discovery and channel selection.
- socket activation capture and tracing/log initialization; the `scripts/dev/` deployment scripts render and install systemd user units.
- Plugin authoring/check/pack/install dispatch into `nuo-plugin-host`.
- Server and CLI release verification, packaging and [deployment](deploy/README.md).

## Upgrade note

Route preferences and spend counters require current SQLite records. The daemon
leaves `route_settings.json` and `connection_usage.json` untouched and ignores
preferences in old catalog caches. File-only history will be absent. Verify
spending limits and prior usage before enabling budgeted connections.

## Quick Start

For a published Linux x86-64 [release](https://github.com/runnuo/nuo-server/releases),
review [install.sh](install.sh) and run `sh install.sh` to install both the CLI
and server. Choose `--cli-only` or `--server-only` for a single component.
Run `sh install.sh --help` for all options. If no release matches your system,
build from source using the steps below.

### Build from source

The standard Linux install uses [systemd user units](deploy/README.md#systemd). The installer builds and installs the host, renders both units, and reloads systemd without starting or restarting the service.

```bash
./scripts/dev/build-and-install.sh            # dev_fast profile (default)
./scripts/dev/build-and-install.sh --release  # shipping profile
systemctl --user enable --now nuo-server.socket
systemctl --user status nuo-server.socket nuo-server.service
```

Deployment scripts install and remove the supervisor units. Process lifecycle belongs to the OS supervisor (`systemctl --user start|stop|restart|status`). For foreground operation use `nuo-server run`.

The server publishes its discovery record under the platform state directory and serves local IPC plus WebSocket/HTTP. Plugins are built and staged by their owning repository, then installed and admitted through the server's public control plane:

```bash
(cd ../providers/commandcode-goat && python3 ../../nuo-lib/scripts/plugin.py build)
nuo-server plugin install ../providers/commandcode-goat/dist/commandcode-goat
nuo-server plugin approve provider commandcode-goat
```

The scaffold/offline authoring commands are available on the server binary itself:

```bash
nuo-server plugin init DIR --kind provider|role|tool-stdio
nuo-server plugin test DIR --hook NAME --input JSON
nuo-server plugin check DIR
nuo-server plugin pack DIR --out DEST
```

## Documentation

- [Getting Started](docs/tutorials/getting-started.md)
- [How-To Guides](docs/how-to/index.md)
- [Architecture Overview](docs/explanation/architecture-overview.md)
- [Wire Protocol Reference](docs/reference/wire-protocol.md)
- [Reference](docs/reference/index.md)
- [Local Verification](docs/dev/local-verification.md)
- [Architectural Decision Records](docs/adr/README.md)
- [Server package boundaries](docs/dev/subsystems.md)
