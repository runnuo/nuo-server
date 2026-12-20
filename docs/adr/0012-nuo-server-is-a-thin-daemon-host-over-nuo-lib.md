---
id: ADR-0012
title: "nuo-server is a thin daemon host over nuo-lib"
status: superseded
date: 2026-12-08
scope: [nuo-server, nuo-lib, nuo-runtime]
superseded_by: ADR-0013
negative_knowledge: true
---

# 0012. `nuo-server` is a thin daemon host over `nuo-lib`

> Current workspace and dependency decisions are in [ADR-0013](0013-daemon-composition.md).

- Status: Superseded by ADR-0013
- Date: 2026-12-08
- Builds on: [ADR-0002](../../../nuo-lib/docs/adr/0002-systemd-socket-activation.md)

---

## Context and Problem Statement

Historically, `nuo-server` was a 20-crate workspace containing both the daemon binary and all reusable Nuo library crates. With `nuo-lib` established as the ecosystem's pure library workspace, keeping library crates inside `nuo-server` would duplicate ownership and block `nuo-desktop` and `nuo-cli` from consuming shared crates cleanly.

## Architectural Decisions

1. **Migrate all library crates and library integration tests out of `nuo-server` into `nuo-lib`.**
   The former library half of `crates/nuo-server` becomes `nuo-lib/crates/nuo-runtime`.
2. **`nuo-server` becomes a single-package binary repository.**
   `nuo-server` retains only:
   - `src/main.rs` (CLI argument parsing, `HeadlessUiBridge`, systemd unit rendering, `LISTEN_FDS` capture, Tokio runtime bootstrap, `plugin` authoring subcommand dispatch, distribution installation)
   - `build.rs` (git/build version metadata)
   - `deploy/` (systemd and launchd unit templates)
   - `docs/` (server lifecycle, operational docs, and ADRs)
3. **Consume `nuo-runtime` and supporting crates directly from `nuo-lib`.**
   `nuo-server` depends on `nuo-runtime`, `nuo-protocol`, `nuo-persistence`, `nuo-plugin-host`, and `nuo-host` from `../nuo-lib/crates/...`.

### Normative Invariants Established

- **[INV-SRV-01] Zero library crates in `nuo-server`.** `nuo-server` is strictly a binary deliverable host; reusable runtime, protocol, and plugin logic lives in `nuo-lib`.

## Consequences & Trade-offs

- **Positive**: `nuo-server` builds fast, has a minimal manifest, and owns solely daemon/container operational concerns (`deploy/`, socket activation, CLI flags).
- **Trade-off**: Running full library/governance test suites happens in `nuo-lib`, while `nuo-server` runs binary/unit-rendering tests.

## Discarded Alternatives (Negative Knowledge)

### Alternative A — Keep a stub re-export library in `nuo-server` for backwards compatibility (rejected)
Leaves dead indirection and violates clean-break KISS discipline. All internal consumers move directly to `nuo-runtime` in `nuo-lib`.
