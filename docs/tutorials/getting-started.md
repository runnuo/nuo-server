# Getting Started with Nuo Server

In this tutorial you build `nuo-server` from a clean clone, start the headless session server, and verify it is ready for client `nuo-cli`.

---

## 1. Build the Server

Build the `nuo-server` binary from a clean clone:

```bash
cargo build --release --bin nuo-server
```

This repository produces the standalone headless `nuo-server` binary. The terminal client lives in [`runnuo/nuo-cli`](https://github.com/runnuo/nuo-cli); shared libraries live in [`runnuo/nuo-lib`](https://github.com/runnuo/nuo-lib).

---

## 2. Start the Session Server

`nuo-server` hosts durable threads across workspaces over local IPC (Unix Domain Sockets) and WebSocket/HTTP control planes:

```bash
# Run in the foreground (local development, containers, or systemd)
./target/release/nuo-server

# Bind a specific port
./target/release/nuo-server --port 9800
```

On startup, `nuo-server` writes its discovery record and bearer token under its own runtime directory (`$XDG_RUNTIME_DIR/nuo-server/` on Linux, falling back to `$XDG_DATA_HOME/nuo-server/`) and listens for client connections.

---

## 3. Connect a Client

Once `nuo-server` is running, connect with the standalone terminal client
([`nuo-cli`](https://github.com/runnuo/nuo-cli)):

```bash
nuo                          # Interactive TUI (auto-discovers local server)
nuo --headless -p "Hello"    # One-shot headless turn
nuo status                   # Inspect server health and hosted threads
```

---

## Next Steps

- [Build and Run](../how-to/build-and-run.md): install `nuo-server`, configure model provider credentials, and deploy with systemd.
- [How-To Guides](../how-to/index.md): connect providers, manage threads, author role plugins, and configure instructions.
- [Architecture Overview](../explanation/architecture-overview.md): understand the standalone server architecture and crate boundaries.
- [Wire Protocol Reference](../reference/wire-protocol.md): inspect the client-server JSON envelope and control plane contract.
