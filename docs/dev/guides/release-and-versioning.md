# Release and Versioning (`nuo-server`)

`nuo-server` is an independent package in its own repository. Its version is
declared in `Cargo.toml`. Shared library versions live in [`nuo-lib`](https://github.com/runnuo/nuo-lib).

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

These development scripts build and install the server from the checkout.
Install plugins through the server's public control plane.

## Release installer

The [release installer](../../../install.sh) downloads the server and CLI from
the same release manifest. It requires curl, Python 3 or jq, and sha256sum
or shasum. The release workflow currently packages Linux x86-64 binaries.
Download the script, inspect it, then run it from the download directory.

```sh
curl -fsSL https://raw.githubusercontent.com/runnuo/nuo-server/main/install.sh -o install.sh
sh install.sh --help
sh install.sh
```

Use `--version vX.Y.Z` for a published tag, `--cli-only` or `--server-only` to
select a component, and `--no-systemd` to leave user units untouched.
Use the same prefix and component options with `--uninstall` to remove them.
The installer checks all requested binary digests before replacing any binary.

Run `python3 -B tests/installer.py` to exercise the installer without network
access or changes to the developer's home directory.
