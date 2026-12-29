# ADR-0035 · Change inputs and reversible schedule migration

Proposed 2026-12-25. Extends [ADR-0034](0034-app-batches-and-publication.md).

## Context

A downstream app can use a published key to decide what to verify locally.
Forwarding an upstream transcript would disclose unrelated material and
let one publisher influence another app's prompt. A legacy team can hold
unsettled proposals and historical approvals bound to a particular ledger.

## Decision

Reuse the scheduler's same-session acyclic change subscriptions and durable
cursor. Require explicit ABI 2 manifest support. Send source, attempt,
time and eligible keys. Keep source validation and cancellation in Server.
The guest owns key selection, roster, prioritization and evidence age.
An unrelated key can consume an attempt with no inference.

Provide a read-only snapshot of a paused, settled schedule. Separate applied
team policy from recorded decisions. Keep conversion in the destination app.
Require a new schedule identity and explicit activation. Keep the original
ledger in place for rollback. A snapshot is a comparison artifact and
contains private data. It grants no permission to restore or execute.

## Consequences

A durable cursor prevents replay after interruption but may skip work.
Revocation can block further dispatch and publication. It cannot undo
an admitted call. Reusing old approvals or rewriting the ledger would
break the link between a decision and the plan it authorized.

Retain the legacy executor while users need its ballots, proposal history
or cost controls. Retirement requires equivalent controls or explicit
migration decisions for those users, plus verified rollback. See the
[operator guide](../how-to/apps.md).
