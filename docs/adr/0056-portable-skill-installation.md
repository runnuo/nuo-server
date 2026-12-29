---
id: ADR-0056
title: "Portable skill installation and bundle receipts"
status: draft
date: 2026-12-29
scope: [nuo-server, nuo-host, nuo-protocol]
superseded_by: null
---

# 0056. Portable skill installation and bundle receipts

Proposed on 2026-12-29. Implemented locally, pending maintainer review.

## Context

A single marketplace listing can refer to a tool with several operations,
one portable skill, or a set of independently installable packages. A skill
can also exist before a marketplace knows about it. Other clients must be
able to open its files directly. A session may discover a skill and still
refuse to load it under the [live capability policy](0055-live-thread-capabilities.md).

## Decision

Keep each member's installation and grants with its runtime host. An owner
can record a reviewed bundle and its resolved member digests on the server.
A bundle receipt records an installation result. It does not establish
current runtime availability or grant any permission. Forgetting a bundle
never deletes a member. An independent skill remains an ordinary directory
whether it arrived alone or through a bundle.

The server selects a [scope-specific destination](../reference/security.md#skill-installation).
The user and project scopes each support a shared directory and a Nuo
directory. Scan the shared directory first within each scope. Include both
project directories in discovery, watching and the Skills trust digest.
A change to either invalidates the previous grant. No install verb grants
project trust. A role can also have private skills under its own data root.

Use owner IPC for [preview and changes](../reference/wire-protocol.md#managed-skill-directories).
Preview reads the complete skill, reports all files and binds the selected
scope, resolved destination, name, content digest and prior installation
to the plan. Installation recomputes the plan, stages the reviewed bytes
and verifies the staging tree before publication. Receipt files live in
private server state, outside scanned directories. Refuse to replace a
user-authored skill or remove changed content. A modified skill remains
visible in the managed inventory so the owner can inspect it.

## Alternatives and consequences

- Scanning a package store would expose old versions and private bundle
  members. Symbolic links also conflict with the existing workspace trust
  rules. Materializing one real directory costs a copy of the selected files.
- Storing receipts inside portable skills would disclose server-local
  metadata to other tools and add generated files to the project trust
  digest. Separate storage makes the installation local to one profile.
  Another profile encountering the same directory treats it as unmanaged.
- One transaction across a private profile and arbitrary workspace
  filesystems is unavailable. Roll back reported filesystem errors. A
  process crash between publication and receipt replacement can leave an
  unmanaged or modified directory. Preserve such content for manual review.
- A dependency can serve several bundles and standalone users. Removing
  it automatically when a bundle is forgotten could break another workflow.

## Verification

The skill host tests exercise stale plans, changes outside Nuo, local name
conflicts, symlinks, first installation into a missing project root, and
trust invalidation. The bundle tests exercise receipt validation, stale
writers and preservation of member files. The independent Wire smoke test
checks that even authenticated WebSocket clients cannot read private
installation records.
