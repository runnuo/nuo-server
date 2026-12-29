# ADR-0017 · Durable scheduling for supervised agents

Accepted 2026-12-24. Extends [ADR-0016](0016-agent-collaboration.md).

## Context

A research plan must survive a client disconnect, an idle thread suspension
and a daemon restart. Calling a model can cost money even when its reply is
lost. Replaying every missed interval on startup would spend unexpectedly
and often ask the same question repeatedly. A timer attached to the parent
runtime would stop when that runtime was evicted.

## Decision

The owner declares plans in the Server domain. Each plan targets the exact
durable ID of a user thread and one granted read-only role. Scheduling is
opt-in. A model, a peer message, a workspace file and a Role Plugin cannot
create a schedule through the scheduling API.

| Owner | Responsibility |
| --- | --- |
| Persistence | Strict configuration, exact conditional writes on the instance writer, read-only inspection |
| `schedules` | Clock arithmetic, concurrency, durable claims, bounded reports and cancellation |
| Daemon | Process ownership, supervision, configuration refresh and shutdown |
| Thread registry | Resolve or resume the exact user thread, check live identity, package digest and admission |
| Agent | Check the mounted adapter, parent grants, execution policy, actual tool effects and child limits |

The scheduler accepts an executor function. It has no dependency on the
session registry or daemon. The existing shared crates already provide the
execution and storage contracts. Keep scheduling in an application module
until another host needs these semantics. The architecture check enforces
this direction.

### Delivery and failure semantics

The daemon holds the instance process lock before recovery. Each schedule
has one versioned SQLite KV row. The key is its ID. Session, role, initial
time and interval bind the ID after initialization. A conditional write
stores the attempt number, due slot and next cursor **before** dispatch.
A second conditional write settles that claim. A stale completion cannot
overwrite a newer state. The scheduler never holds a database transaction
across an inference call.

A recurring plan keeps its original phase. Late wakeups coalesce into the
latest due occurrence, and ticks during a live run are skipped. One-shot
plans consume their only slot at claim time. A deadline, rejection, failed
provider call, cancellation or interruption consumes an attempt. Existing
provider retries remain inside that attempt. Storage failures back off and
re-read the durable cursor. They cannot authorize speculative dispatch.

A daemon that inherits an unfinished claim records `interrupted`. The
upstream may already have accepted a request. The old occurrence is never
automatically replayed. This deliberately permits a missed run if the host
died after the claim and before transmission. It gives no guarantee of
exactly-once execution at external services. The existing SQLite durability
policy covers ordinary process restarts. Machine power loss and restoration
of an older database backup can roll back the cursor.

### Alternatives and limits

Injecting a chat message could expose the conversation and interactive
tools to unattended work. Instead, a timer calls the typed spawn runtime
with no human reply route and a fresh child. Only a read-only policy with
read-only resolved implementations is accepted. The scheduler neither
inherits peer links nor grants automatic approvals.

A separate job broker or distributed lease protocol would add another
authority for the same single-process deployment. The instance lock and
atomic compare-and-exchange suffice here. A multi-host deployment would
need a shared clock and ownership protocol. Calendar rules and persistent
group boards remain separate. [ADR-0018](0018-scout-events-and-findings.md)
adds owner signals, scoped memory and change-triggered followers.

## Verification

The [operator guide](../how-to/scheduled-scouts.md) includes two disabled
plans. The [scheduler tests](../../src/schedules/tests.rs) exercise clock
jumps, ownership, stale results, cancellation, recovery, limits and failed
providers. The [process tests](../../tests/e2e/schedules.rs) hold an actual
loopback inference connection open, revoke a grant or kill the isolated
server, and verify the next run and the durable result.
