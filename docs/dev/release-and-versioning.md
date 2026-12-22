# Release and Versioning (`nuo-server`)

`nuo-server` is an independent package in its own repository. Its version is
declared in `Cargo.toml`; shared library versions live in `../nuo-lib`.

## Versioning

- The binary embeds its package version plus git revision/dirty/build-time
  metadata from `build.rs`, exposed as `nuo-server --version`.
- Wire compatibility is negotiated by the protocol number in discovery records
  and the handshake. Deploy `nuo-server` and clients together when the protocol
  number changes.
- Client self-update (`nuo update`) replaces only the CLI image; server
  self-update (`nuo-server update`) replaces only the `nuo-server` binary and
  never restarts the running service. After updating the server binary, restart
  it through your supervisor (`systemctl --user restart nuo-server.service`).
- Paired release binaries, systemd units, `nuo-release-manifest.json`, and
  `SHA256SUMS` are packaged and published directly by
  `.github/workflows/ci.yml` on `v*` tags.

## Local Build/Install

```bash
./scripts/dev/build-and-install.sh            # dev_fast profile (default)
./scripts/dev/build-and-install.sh --release  # shipping profile
./scripts/dev/build-and-install.sh --no-build
./scripts/dev/uninstall.sh
```

No script in this repository builds or installs other repositories; plugins are
installed through the server's public control plane.
