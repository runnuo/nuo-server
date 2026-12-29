# ADR-0051 · Durable owner questions in scheduled workflows

Accepted 2026-12-26. Extends [ADR-0042](0042-workflow-deadlines-and-recovery.md)
and [ADR-0049](0049-workflow-abi-v3-tool-and-human-gates.md).

## Context

A background draft review may need to wait for the owner while the daemon
restarts. Creating another schedule attempt would spend the task budget
again. Holding a worker permit for the duration could starve unrelated plans.

## Decision

The owner opts in per plan with `[schedules.app].human_wait_secs` between
1 and 86400. When omitted, an unattended `AwaitHuman` still yields the
unsuccessful receipt described in ADR-0049. Interactive sessions keep
their live question broker.

The shared protocol defines a bounded question, choices and an exclusive
deadline. The scheduler limits that deadline to the remaining cycle budget.
Elapsed wall time during a suspension counts toward the budget, including
time the daemon spent offline. Returning to a time before the question was
issued invalidates the wait.

The schedule ledger stores the question and continuation together. It
retains the original attempt, input event, receipts, checked pages and
charges. A fingerprint binds the continuation to the plan, delegation
grants and any upstream observation. The worker releases its admission
permit. Restart recovery preserves only a valid suspended claim under the
current configuration. Other unfinished claims retain their interruption
semantics.

Only the local owner channel can submit an answer or cancel a question.
Both operations require a fresh management preview and confirmation.
The preview covers the exact question, requested choice, configuration
and saved ledger. The confirmation rechecks the current plan and grants,
then compares and swaps the stored ledger. A stale or competing request
cannot overwrite the first resolution. The question ID alone confers
no authority.

The host checks the encoded receipt against the guest input limit before
consuming the question. An oversized answer leaves cancellation available.
Persisting an answer binds the exact selected label or submitted fields
to the continuation. A saved label with only a pending question's fingerprint
cannot establish the owner's decision and is cancelled during recovery.

An answer persists before the worker reacquires a permit. Resumption
rechecks the question deadline, pinned package, original source evidence
and operation budgets. It appends one human receipt to the saved event
without claiming another run. A new dispatch first replaces the suspension
with its own durable reservation. A crash during a pure guest decision
can repeat that decision. A crash after a reservation leaves an ambiguous
operation interrupted.

## Consequences

Expiry and cancellation settle the attempt and retain its charges.
Answers grant no write permissions. Prompt text and choices are untrusted
guest content. Owner inspection exposes the question while the continuation
and prior results remain in the private database. Editing a suspended
plan or changing its delegation grants can invalidate the outstanding
question. An operator should resolve or cancel a pending question before
changing plans.
