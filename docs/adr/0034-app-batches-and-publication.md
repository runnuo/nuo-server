# ADR-0034 · Application batches, tracking and owner decisions

Proposed 2026-12-25. Extends [ADR-0032](0032-agent-and-app-boundaries.md)
and [ADR-0033](0033-source-nominations.md).

## Context

Independent tasks should overlap when grants allow. A scheduler already
owns admission, metering and recovery. Simultaneous child calls cannot each
receive the full remaining monetary allowance. Reports can contain sensitive
diagnostics and must never become an implicit notification payload.

## Decision

ABI 2 adds a flat batch of independent role prompts and an optional list of
typed findings on successful settlement. The host validates all members
before dispatch. Each worker already holds one global slot. It takes only
immediately available extra slots, preventing several workers from blocking
one another while holding permits. A spending threshold forces single-child
waves. A wave is one durable reservation. The ordered join owns every child
future until settlement, with no detached jobs. Failure during a wave consumes
the attempt. Recovery cannot reconstruct unobserved provider charges.

Reuse the existing observation window, conditional ledger write, change
subscriptions and inbox acknowledgements. An invalid tracked change rejects
the state replacement. Failed cycles can store diagnostics without publishing.
The notice channel carries only counts and a schedule reference. Preserve
legacy notice identifiers for reconnect deduplication. New application
notices use the schedule namespace.

The application package owns questions, approval, feedback, deadlines,
source assignments and evidence thresholds. An owner edits typed settings.
A model cannot change settings or decide which roles are admitted.
The host never interprets an application's feedback or agenda. A separate
workflow language, second job queue and application-specific Wire commands
would duplicate existing responsibilities.

## Compatibility and limits

Old packages are selected by manifest ABI. ABI 1 cannot emit the new actions.
A schedule's data version is separate from its executable ABI. Retain the
old team execution path for existing records. A plain fixed watch can
generate a disabled application draft, preserving the notification level.
Historical approval references, adaptive strategy proposals, weighted
probe accounting, roster ballots and shared exploration require the original
team implementation. Do not convert these into implicit settings approvals.
A retirement decision requires comparable owner actions and tested recovery
for those records.

## Checks

The decision is exercised by ordered wave and atomic tracking tests, ABI 1
compatibility fixtures, two compiled guest packages, an isolated daemon
review, and Scout tests for feedback, revoked milestones and interrupted work.
