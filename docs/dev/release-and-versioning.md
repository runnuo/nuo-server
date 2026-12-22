# Release and Versioning (`nuo-server`)

`nuo-server` is an independent package in its own repository. Its version is
declared in `Cargo.toml`; shared library versions live in `../nuo-lib`.

## Versioning

- The binary embeds its package version plus git revision/dirty/build-time
  metadata from `build.rs`, exposed as `nuo-server --version`.
- Wire compatibility is negotiated by the protocol number in discovery records
  and the handshake. Deploy `nuo-server` and clients together when the protocol
  number changes.
- Client self-update (`nuo update`) only replaces the CLI image. Server upgrades
  are performed through this repository's binary install and supervisor restart
  (`scripts/dev/build-and-install.sh` or an equivalent package deployment).

## Local Build/Install

```bash
./scripts/dev/build-and-install.sh            # dev_fast profile (default)
./scripts/dev/build-and-install.sh --release  # shipping profile
./scripts/dev/build-and-install.sh --no-build
./scripts/dev/uninstall.sh
```

No script in this repository builds or installs other repositories; plugins are
installed through the server's public control plane.
