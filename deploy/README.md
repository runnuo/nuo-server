# Deployment

`nuo-server` is a foreground process. A supervisor (systemd, a container
runtime) owns restart policy and log capture; the server never forks.

Two postures are supported:

| Posture | Flag | Listener | Authentication |
| :--- | :--- | :--- | :--- |
| **Local** (default) | — | `127.0.0.1:<port>` + Unix domain socket | Bearer token on loopback (`[server] local_auth = true` by default); the UDS is protected by filesystem permissions |
| **Public** | `--public` | `0.0.0.0:<port>` | Bearer token is mandatory |

## Public exposure requires TLS

`--public` serves **plaintext** `ws://`. The bearer token is a full control-plane
credential: anyone who can read the wire can drive the server, including tool
execution. Never expose the listener directly to an untrusted network.

Terminate TLS in a reverse proxy and forward to the loopback listener:

```nginx
server {
    listen 443 ssl;
    server_name nuo.example.com;

    ssl_certificate     /etc/letsencrypt/live/nuo.example.com/fullchain.pem;
    ssl_certificate_key /etc/letsencrypt/live/nuo.example.com/privkey.pem;

    location / {
        proxy_pass http://127.0.0.1:9800;
        proxy_http_version 1.1;
        proxy_set_header Upgrade $http_upgrade;
        proxy_set_header Connection "upgrade";
        proxy_set_header Host $host;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
        proxy_read_timeout 3600s;
        proxy_send_timeout 3600s;
    }
}
```

Caddy equivalent:

```caddyfile
nuo.example.com {
    reverse_proxy 127.0.0.1:9800
}
```

Run the server as `nuo-server` (loopback) and point clients at
`wss://nuo.example.com`. Add connection limits and request-rate limits at the
proxy. The server does not rate-limit authentication attempts. Use separate OS
users, directories and instances for distinct trust domains. Clients accept
cleartext only for literal loopback IP addresses.

## Token handling

- A token is generated on every server start and published in the owner-only
  (`0600`) discovery record at `$NUO_HOME/nuo-server/instance/server.json` (or
  `$XDG_RUNTIME_DIR/nuo-server/server.json` when `NUO_HOME` is unset).
- The token is a single shared credential for the whole control plane. Rotating
  it means restarting the server; clients must be updated with the new value.
- Clients may pass it as `Authorization: Bearer <token>`; browsers use the
  `Sec-WebSocket-Protocol: bearer.<token>` subprotocol because they cannot set
  headers.

## Health and readiness

| Endpoint | Meaning |
| :--- | :--- |
| `GET /healthz` | Process is up; reports version, phase, persistence health |
| `GET /readyz` | `200` only when the server admits work and the durability writer is healthy; `503` during startup/drain or while persistence is recovering or down |

Both are unauthenticated and readable by any client that can reach the port;
keep the listener on loopback unless a proxy fronts it.

## Data, backups, and retention

- Durable state lives under the data directory (`nuo.db`, per-session journals,
  content shards, CAS blobs). Directories are created `0700`, files `0600`.
- The persistence layer can produce verified snapshots with SQLite
  `VACUUM INTO` and keeps a bounded rolling set. Back the data directory up on
  the host's normal schedule as well; a snapshot alone does not cover the
  journal and blob stores.
- Logs roll daily and retain 14 files by default (`NUO_LOG_RETENTION`).

## Resource limits

Each connection table admits up to 128 TCP connections across its listeners.
HTTP probes share this budget. Header classification is limited to 16 KiB.
Classification, HTTP handling, WebSocket handshake and initial Hello have
separate 10-second deadlines. There is no per-client quota. Keep room for probes
and set the following limits at the proxy and supervisor.

- a maximum number of concurrent WebSocket connections,
- an upstream idle/read timeout that matches long agent turns (the examples
  above use one hour),
- a memory/CPU limit on the service (systemd `MemoryMax=`, container limits).

## systemd

The standard Linux installation uses the systemd user manager. Run as
the account that owns the data with `NUO_HOME` unset. From a checkout,
`./scripts/dev/build-and-install.sh` builds and installs the binary, renders the
`deploy/systemd/` templates into `~/.config/systemd/user/` with the absolute
executable path, and reloads systemd without starting or restarting the running
service. Review the backup procedure below before an upgrade. The
`nuo-server` binary has no service subcommand and does not render or install
units; deployment scripts own registration while the OS supervisor owns process
lifecycle.

```bash
./scripts/dev/build-and-install.sh            # dev_fast profile (default)
./scripts/dev/build-and-install.sh --release  # shipping profile
systemctl --user enable --now nuo-server.socket
systemctl --user status nuo-server.socket nuo-server.service
systemctl --user is-enabled nuo-server.socket
journalctl --user -u nuo-server.service -n 50
```

Enable the socket on first install so loopback port 9800 and the user runtime
Unix socket activate the service on demand. An enabled socket and disabled
service are expected. The user manager must be running for activation. Stopping
only the service allows reactivation.

| Operation | systemd user manager |
| --- | --- |
| Start | `systemctl --user start nuo-server.service` |
| Restart | `systemctl --user restart nuo-server.service` |
| Stop both | `systemctl --user stop nuo-server.socket nuo-server.service` |
| Inspect | `systemctl --user status nuo-server.socket nuo-server.service` |

Use `./scripts/dev/uninstall.sh` to stop and disable both units, remove the unit
files and remove the installed executable. For a separate foreground instance
use an isolated `NUO_HOME` and `nuo-server run --port 0`. Use
`nuo-server plugin --help` for plugin commands. Inventory, installation, reload
and admission require a running local instance. The host CLI uses the shared
Wire transport without linking the terminal application.

`deploy/systemd/nuo-server.service` is a hardened user unit. It runs the server
in the foreground with `Restart=on-failure` and a 30-second stop budget; set
`[server] shutdown_grace_secs` at or below `TimeoutStopSec`.

## Paired Linux releases

The release target is x86_64 Linux GNU. Check out `nuo-lib`, `nuo-cli` and
`nuo-server` side by side. A tag build requires the same `v<version>` tag in
all three repositories, matching Cargo versions and clean checkouts. Protect
the tags against changes. Tag the library first, then CLI, then Server.
Ordinary pull requests use sibling main branches. Coordinate incompatible
changes in a staging checkout before merging.

Server CI tests the two executables together before publishing. Archive
`sources.json`, `SHA256SUMS`, the release manifest and both binaries together.
Verify checksums against the trusted release before deployment. A digest from
the same host as an artifact detects corruption and relies on the integrity
of the publishing account. It does not provide an independent signature.
CLI self-update requires HTTPS on all hops and an exact protocol match.
Deploy protocol changes as a pair. Retain the previous CLI alongside the
previous Server and use the corresponding pair for rollback.

## Maintenance window and recovery

1. Block external admission, drain clients and stop scheduled CLI invocations.
   Record the installed pair, unit files, data path (`nuo-server --print-data-path`)
   and discovery path (`nuo-server --print-discovery-path`). Never log the token.
   Confirm capacity for a full copy plus writes during the window.
2. For a complete backup stop both user units together with
   `systemctl --user stop nuo-server.socket nuo-server.service`. Ensure there
   are no foreground writers. Copy the entire data tree, state and config
   with permissions intact to a private encrypted destination. Include
   journals, shards, blobs, plugin state and credentials. Keep an independent
   off-host copy. Exclude ephemeral sockets and discovery records.
3. The local dev script `scripts/dev/build-and-install.sh` atomically replaces
   `${PREFIX:-$HOME/.local}/bin/nuo-server`, renders the standard user units,
   and reloads systemd. It does not start or restart the service, nor does it
   perform data snapshots or rollback; take the offline backup in step 2 before
   upgrading production data, then restart `nuo-server.service` explicitly via
   `systemctl --user restart nuo-server.service` (or `enable --now
   nuo-server.socket` on first install). Custom units or paths require a
   separate supervised rollout.
4. Keep clients disconnected through readiness. Verify `/readyz`,
   `nuo status --check --json`, history and a controlled turn. A restart rotates
   the remote token. Refresh the secret before resuming remote traffic.
5. On a failed start or interrupted upgrade, keep admission blocked, stop both
   units (`systemctl --user stop nuo-server.socket nuo-server.service`),
   preserve the failed data tree for inspection, restore the matching backup
   and prior binaries, run SQLite integrity checks offline, and verify a
   private restart before resuming traffic.

## Qualification

Run `python3 -B tests/recovery.py` and
`python3 tests/qualification.py --workers 6 --rounds 300` after the paired
release builds. Both use disposable data and a local provider. The second
test gates on complete turns, distinct thread IDs, the same inventory after
SIGKILL and cold restore, SQLite integrity and a new turn. The default
512 MiB RSS, 512 MiB catalog WAL and 256 descriptor ceilings are test regression limits. Derive
operational alerts from a measured production workload.

Use `--seconds 86400` for a one-day soak on a dedicated staging volume.
It creates a new batch of threads approximately once per second. Size the
volume for both the live database and its full copy. Monitor free space,
WAL size, error rate, queueing, p95 completion, memory and descriptors.
Exercise the target provider, proxy reconnect, disk exhaustion and restore
under the actual supervisor before broad rollout. Record recovery time
through the first successful turn and reconcile all acknowledged writes.
