# Install an isolated third-party tool

Use `nuo-server plugin install DIR --isolated` for a third-party calculation tool. This local owner command only accepts a standalone `isolated-stdio` package. It takes a private snapshot of the manifest and executable, verifies the staged digest and passes that snapshot through the existing Wire 54 owner IPC install request. The daemon validates the package again. No installation script runs.

Keep ordinary `stdio` packages restricted to code you trust with your account. The legacy `confined` flag alone provides no process isolation. Do not remove `--isolated` to work around a failed installation.

## Package contract

The [sample package](../../../nuo-lib/examples/marketplace/README.md) provides a complete build and verification procedure. The package consists of a `tool.toml` and a static executable at `bin/<id>`.

```toml
schema_version = 1
id = "sealed-math"
name = "Sealed Math"
version = "1.0.0"
description = "Multiply two integers in a single isolated process."
runtime = "isolated-stdio"
command = ["bin/sealed-math"]

[permissions]
confined = true

[provides]
tools = ["sealed_math"]
```

- Use a lowercase kebab-case ID of at most 64 bytes. The only exported name is the ID with hyphens replaced by underscores. Built-in names, aliases and collisions with trusted tools are unavailable.
- The [manifest validator](../../../nuo-lib/crates/nuo-protocol/src/plugin/isolated.rs) permits standard descriptive metadata. It rejects extra permissions, configuration, dependencies, alternate commands and unknown fields. Each executable must be a regular static Linux x86_64 ELF file of at most 32 MiB. Scripts, dynamic library dependencies, interpreters and symlinks are rejected.
- Use `plugin check DIR` to inspect the source digest. Compare the installed ID, runtime, version and digest in `plugin list --json` before using `plugin approve tool ID`. An approval applies to those bytes. The host checks the installed digest and live grant before a call, again before sending arguments and before accepting the result. Treat descriptions and returned text as untrusted. Do not pass secrets in the arguments.

The approval command selects a tool by ID. The daemon computes the digest at approval time. Avoid concurrent installs during review. Run `plugin list --json` again after approval and check that `admission` is `trusted` and that the digest still matches the one you reviewed. Revoke the grant if it differs.

## Upgrade or withdraw

Use `plugin install DIR --isolated --force` for a replacement. Changed content needs higher SemVer precedence. Build metadata alone cannot advance the version. The package cannot switch between ordinary and isolated execution in place. A replacement that breaks an installed agent's version binding or fails dependency inspection is refused. The old package remains in place. A successful change requires a fresh approval and a new session. Automatic trust through an offline distribution and activation as a mixed bundle member are unavailable.

Use `plugin revoke tool ID` to withdraw approval. Even if the image becomes unreadable, the host can deny the previously stored digest. Revocation cannot recall data already passed to a process. Use `plugin uninstall tool ID` after reviewing dependencies. An explicit `--force` can remove a damaged executable with an identifiable manifest and can leave dependents without their tool.

## Execution boundary

The [Linux driver](../../../nuo-lib/crates/nuo-host/src/isolated_tool/linux.rs) requires a system Bubblewrap executable, usable user namespaces, sealed memory files, `close_range` and seccomp. It starts from an empty root, mounts only the verified program at `/tool` read-only, separates PID, network, IPC, UTS and user namespaces, and drops capabilities. It clears the host environment and closes inherited descriptors. The protocol uses stdin and stdout. Stderr goes to a null sink. For the underlying mechanisms, see the [Bubblewrap options](https://manpages.debian.org/trixie/bubblewrap/bwrap.1.en.html) and [Linux seccomp filter documentation](https://docs.kernel.org/userspace-api/seccomp_filter.html).

The syscall filter checks the architecture and defaults to denial. The permitted calls cover entry into `/tool`, memory, timing, signal handling, basic runtime support, pipe I/O and exit. The guest cannot open files, create processes or open sockets. `execve` can replace the current image with the same program inside the empty root. A program can consume up to 256 MiB of address space and 30 CPU seconds. The host separately imposes a ten-second call deadline. Core dumps are disabled.

Only Linux x86_64 is supported. An unsupported platform, missing driver, namespace error or failed handshake leaves the tool unavailable. Installation or approval alone does not prove that the host can launch it. The host never retries an isolated launch as ordinary stdio. This scope excludes build scripts, distribution service integrity, publisher identity and other native runtimes.

## Stdio v2 subset

Discovery opens a separate process. Each execution uses a fresh process and must repeat the same descriptor. A tool handles one `initialize` request and at most one `execute` request, one JSON line per frame, at most 64 KiB per frame. Use a direct, read-only descriptor with effect class `none`. Its object schema must set `additionalProperties` to `false` and can have at most 16 named string, integer, number or boolean fields. No aliases, preview, automatic retrieval, control-flow effects, callbacks or interactive input are permitted.

The host sends validated arguments, a fixed call ID and empty session context. It accepts a single successful `Text` result of up to 16 KiB followed by a clean exit. A nonzero exit, another frame, a notification or a callback fails the call. See the [adapter](../../crates/nuo-plugin-host/src/tool/isolated.rs) and [process tests](../../tests/e2e/marketplace.rs).
