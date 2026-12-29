# ADR-0044 Owner-reviewed workflow inputs

Accepted 2026-12-25

## Context

A workflow author understands the business settings. The daemon controls
agent grants, dispatch, budgets and access to pages. When the same URL is
both a plugin input and a host permission, editing the two lists separately
can leave stale access. CLI and Desktop need a consistent setup experience.

## Decision

The immutable workflow declares bounded inputs in its manifest. The paused
preset supplies the only defaults. The shared protocol describes scalar
fields and one bounded group of records. One column may supply the complete
list of permitted pages. The package loader verifies the projection against
the preset. The owner inventory exposes only declared defaults. Shared action
catalogs omit the form.

The server resolves changes through the schema and separately interprets a
closed set of owner policy keys. It validates the resulting schedule, checks
dependencies and probes a single decision. A local owner reviews the exact
proposal including page access and server-wide grants. Confirmation recomputes
the proposal under the cross-process writer lock and live configuration guard,
publishes `server.toml` atomically, updates the in-memory schedule configuration
immediately, and incrementally synchronizes `[collaboration].spawn` across any
already-hosted sessions (revoking removed grants immediately, preserving
existing pinned role digests without re-reading disk, and admitting newly
granted roles without requiring a parent session restart). A separate action
publishes the first signal. Scheduled execution still checks current policy.

## Consequences

New workflows can reuse both clients without shipping UI code. This contract
has no expressions, arbitrary configuration paths, secret inputs or plugin
callbacks for rendering. Cross-field business rules remain in the workflow.
The schema applies to creation only. Existing checkpoints keep their original
settings. Automatic clocks and advanced configuration remain owner-managed
through the schedule file. A manual cooldown only limits trigger frequency.

Verify with the protocol input tests, the server setup integration tests and
the Desktop local IPC and authenticated WebSocket fixtures.
