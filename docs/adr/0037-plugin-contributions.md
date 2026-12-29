# ADR-0037 · Plugin packages and contributions

Proposed 2026-12-25.

## Context

A vertical workflow needs a portable distribution that all clients can
discover. Embedding each workflow in three binaries ties its release to
all three hosts. A general executable client plugin API would also require
multiple runtimes and trust policies.

## Decision

Make the orchestration package an independent repository under `nuo-ext-<name>/`.
Keep its schema in nuo-protocol and its loader in nuo-plugin-host. Package
v1 combines one ABI 2 decision module, declared actions and optional role
templates and preset. Existing tool, role and provider packages retain
their own loaders. The package schema and the decision ABI evolve separately.

## Schema 2 distributions

[ADR-0035 in nuo-lib](https://github.com/runnuo/nuo-lib/blob/main/docs/adr/0035-extension-provides.md)
adds a general distribution format. Scout uses it to ship a workflow and
two agents. Review remains a standalone workflow. Use the workflow digest
when pinning a schedule.

## Consequence

Scout and Review ship independently. Another workflow using these operations
can be added without a client release. A new operation needs a protocol
decision and explicit host support.
