# How to Build and Run Nuo Server

Build and install the standalone `nuo-server` binary, configure model provider credentials, and run it locally or under a service manager.

---

## Before You Start

- **A model provider credential.** Every turn routes through a named connection; see [Connect a Model Provider](connect-a-provider.md).
- **A Unix-family host for full local IPC support.** Linux and macOS are the primary targets for Unix Domain Socket discovery and process-group supervision.
- **Rust toolchain.** The pinned toolchain in `rust-toolchain.toml` installs automatically through `rustup`.

---

## 1. Build and Install

```bash
cargo build --release --bin nuo-server
# Or install and register the user service from this checkout
# (`dev_fast` by default for fast rebuilds; pass `--release` for shipping):
./scripts/dev/build-and-install.sh
```

Verify the binary:

```bash
nuo-server --version
nuo-server --help
```

---

## 2. Run the Server

```bash
# Start in the foreground on the default local IPC + WebSocket/HTTP listener
nuo-server run

# Specify a port explicitly
nuo-server run --port 9800
```

### Service Deployment (`deploy/`)

Follow the [Linux systemd installation and lifecycle guide](../../deploy/README.md#systemd). Inspect both units with `systemctl --user status nuo-server.socket nuo-server.service`.

Production deployment manifests (such as systemd user units) live under `deploy/`. When running under a service manager or container, run `nuo-server` in the foreground so the supervisor owns restart policy and stdout/stderr logs.

---

## 3. Configure Model Providers

Nuo is connection-oriented: a thread routes to a named connection, and its model catalog comes from that connection.

- **Static API keys** live in `$XDG_STATE_HOME/nuo-server/credentials.toml` (mode `0600`) or are referenced by environment variable (`api_key_env`) in `connections.toml`.
- **OAuth subscription tokens** live in `$XDG_STATE_HOME/nuo-server/auth.toml` (mode `0600`).
- Raw secrets never enter `$XDG_CONFIG_HOME/nuo-server/` or versioned project files.

Example `connections.toml` entry using an environment variable:

```toml
[[connections]]
name = "deepseek"
provider = "deepseek-api"
api_key_env = "DEEPSEEK_API_KEY"
```

Provider packages may declare an `api_key_env` fallback (for example `OPENCODE_API_KEY` or `COMMANDCODE_API_KEY`); otherwise declare the credential in `connections.toml`.

For full OAuth and BYOK setup, see [Connect a Model Provider](connect-a-provider.md).

---

## 4. Connect Clients

`nuo-server` is strictly headless. Drive it through:

- **[`runnuo/nuo-cli`](https://github.com/runnuo/nuo-cli)** — interactive TUI, headless one-shot CLI (`nuo --headless -p "..."`), and read-only diagnostics (`nuo status`, `nuo status --check`, `nuo status --info`).
- Any custom client implementing the [Wire Protocol Reference](../reference/wire-protocol.md).
