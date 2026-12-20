---
id: ADR-0013
title: "Daemon composition and integration tests"
status: accepted
date: 2026-12-20
scope: [nuo-server]
supersedes: ADR-0012
---

# 0013. Daemon composition and integration tests

The daemon composes `nuo-agent`, local workspace access and the server-owned `nuo-model-routing` in the root application package. This host also implements process execution, tool effect capture and reversal, provider trace storage, skill loading and media persistence. It owns session and unattended policy, the persistent trust ledger, plugin admission, project inventory and skill discovery, downloads, caching and watching. The loader and trust digest must use the same inventory. Persistence consumes authorization types without linking the agent loop.

Verify the daemon with an independent Wire peer, plugin sandbox tests and host E2E. The CLI binary remains a test client and a paired release artifact. The daemon does not run sibling unit suites or govern their internal dependencies. Only the test target reads fixture manifests. A staged test package passes through the production directory loader and admission checks. Keep test helpers under `#[cfg(test)]` or in the external suite. The daemon build graph excludes test path overrides and mock HTTP servers. This replaces the runtime placement in ADR-0012.

The root package owns daemon assembly and live session orchestration.
Keep connection handling, session state, plugin execution, routing and storage
in separate packages with the [documented dependencies](../dev/subsystems.md).
Run tests that replace the global model catalog in their own integration
process so parallel unit tests keep a stable catalog.

Keep trust evaluation in `nuo-trust`. The caller supplies the inventory digest,
grant and time. Persistence owns the ledger and the host enforces the result.
The daemon installs its writer after migrations. Handles to one live database
share usage and route mutation state. Credentials, configuration and installed
plugin roots remain process-scoped. Run independent profiles in separate processes.

Run `python3 scripts/check_architecture.py` from this workspace to check its dependencies.
