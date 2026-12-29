# ADR-0045 Online workflow lifecycle and retained history

Accepted 2026-12-25

## Context

A workflow owns a durable event cursor, attempts, model usage and plugin
checkpoint. Editing trigger identity after dispatch can invalidate the
cursor. Updating a workflow's sources can invalidate evidence even when
the state format version stays the same. Automatic execution also changes
when the owner can incur charges.

## Decision

Use the existing owner IPC boundary and configuration writer lock. The owner
reviews each transition separately. The server rebuilds the proposal on
confirmation and binds it to the original file, ledger, applicable signal
and review. Revision switching retains its separate offline procedure.

Pause can interrupt work. Edits, resume and archive require a paused plan
with no unfinished claim or ledger conflict. Verify edited inputs against the
pinned manifest and the first decision using the saved checkpoint. If the
existing ledger rejects the new identity, use a fresh plan. The plugin still
validates each subsequent cycle. The one-decision check cannot establish
that all future decisions will succeed.

Keep edits paused. Require a lifetime spending limit for periodic scheduling
through this interface and review imminent work before resume. Never raise
an existing monetary cap. Existing schedule files remain supported.

Serialize the durable claim with the final live authorization check. A
configuration refresh reads the file under the same live configuration
guard used to publish an owner change. Atomic replacement follows a final
file and ledger comparison. Whenever `[collaboration].spawn` changes through
setup, lifecycle management, or file reload, the daemon incrementally
synchronizes every hosted session's live `SpawnCatalog` (immediately removing
revoked roles, keeping unchanged plugin roles pinned to their original content
digests, and admitting newly granted roles without restarting hosted parent
sessions). A stale worker must pass the new policy before claiming work.
Cancellation cannot refund requests already sent.

Archive removes the schedule declaration after checking dependents. It
leaves shared grants, signals and existing ledger rows intact. Unused plans
without a ledger leave no history. Retained records remain inspectable by
ID and prevent new setup from reusing that ID.

## Verification

The setup, management and revision suites under `tests/e2e/schedules/app`
exercise real daemon transitions, stale reviews, checkpoint rejection,
manual and clock dispatch, and retained history. Desktop verifies owner
IPC and rejection over authenticated remote connections.
