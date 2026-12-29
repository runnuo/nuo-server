# ADR-0042 Workflow deadlines and recovery

Accepted 2026-12-25

## Context

A schedule claim can span several decisions, direct reads and child batches.
A per-child timeout leaves the overall duration dependent on the number
of waves. Restarting an ambiguous request can duplicate provider spend.
A successful child answer alone cannot prove that an article was read.

## Decision

The scheduler owns the claim, clock and cancellation tokens. One optional
monotonic deadline starts at claim time. Every child uses the earlier of
its own timeout and the shared deadline. Check the deadline before reserving
a wave, before starting work and before accepting a settlement. Let in-flight
children observe cancellation and persist their measured usage. Cleanup,
durable writes and an already running bounded WASM decision may finish later.
The deadline limits admission and acceptance of results.

A reservation consumes the attempt. On restart, mark unsettled work
interrupted, preserve committed workflow state and retain unknown usage.
Never automatically reissue a consumed event or an unfinished child.

An optional failure delay uses consecutive failed, timed out or interrupted
reports from the existing ten-entry history. Double the base delay per
additional failure, capped at one hour. A success or cancellation breaks the
streak. The delay is a lower bound on the next eligible time. The original
cadence still determines the most recent missed slot. Event plans additionally
require a new eligible event. No extra retry queue or persisted timer exists.

The host records bounded task outcomes, elapsed milliseconds, unavailable
pricing and typed reader status. Store no prompts, article bodies or reader
error strings in the charge record. The guest decides which evidence qualifies
for publication. A reader may raise its configured page allowance within
its own limits. Truncated pages never qualify for a complete receipt.

## Consequences

Existing plans keep their previous timing when the options are absent.
The effective delay survives daemon restart and can change when an owner
edits the policy. An already transmitted request may incur charges after
cancellation. Unknown costs block further budgeted dispatch. A successful
execution may still yield a rejected workflow result.
