# ADR-0018 · Event triggers, scout memory and review alerts

Accepted 2026-12-24. Extends [ADR-0017](0017-durable-schedules.md).

## Context

A timer can start a scout. It cannot tell whether the scout found new
evidence, decide which results merit review or remember which changes have
already started another task. Replaying whole conversations across research
runs would mix unrelated tasks, grow the context and expose untrusted text.

## Decision

Keep one worker and one durable execution cursor per schedule. Time, local
signals and changes to a tracked plan are alternative triggers. All paths
use the same limits, role checks, supervision and cancellation. Plain timed
schedules keep the old model contract and their existing ledger rows.

| Component | Owns | Authority |
| --- | --- | --- |
| Server configuration | Clock, event source, role, tracking and notification policy | Only the owner configures the graph |
| Local signal store | Latest token per topic and recent producer IDs | Wake a preconfigured plan with no supplied instructions |
| Schedule ledger | Consumed event, attempt, observations, change set and alerts | One conditional SQLite write per state transition |
| Session registry | Routing a committed alert and rechecking the live session | Only the original session may see a live hint |
| Subscription forwarder | A single reconnect lookup and coalescing a racing live alert | Scoped to one subscription generation |
| Owner CLI | Inspect reports, receive updates and advance read receipts | Local instance, available while the daemon is offline |

### Inputs and fan-out

A named signal represents a request to look again. Producers can publish
through the local CLI even while the daemon is down. Atomic replacement
under a per-key file lock avoids opening a second writer against the
instance database. A fresh UUID marks each accepted signal. The last 64
distinct producer IDs protect against immediate replay. Only the token
enters the execution ledger. No producer-controlled payload enters a model
prompt. One topic may have multiple independent subscribers.

A change edge has one named upstream plan. Only a tracked plan in the same
session may supply evidence. Validation rejects unknown references,
self-dependencies, cycles and ambiguous triggers. The active grant check
walks the dependency chain. A pause or revoked grant blocks descendants.
A change set is passed as bounded, explicitly untrusted evidence. No parent
conversation or unrelated schedule is shared. The downstream plan chooses
its own approved role and instructions.

Each subscriber coalesces pending events into the latest state. The claim
stores the consumed token or upstream attempt before execution. A failed or
interrupted run therefore does not silently repeat a potentially billed
call. An in-process broadcast shortens the wait after an upstream commit.
Workers reread durable state after startup, lag, cooldown and periodic
reconciliation. Reliable processing of every event in order would need
a queue with different ownership and retention semantics.

### Observation and delivery

Tracking requires an explicit structured answer. Validate the full batch
before changing memory. Within one plan, a key identifies the subject.
A change to the normalized summary or exact source URL updates evidence.
A change only to model-assigned priority cannot promote old evidence.
Absent keys do not imply a retraction. Only a bounded recent selection
enters the next prompt. This supports deterministic comparison without
an embedding service, a second inference, or a global memory index.

The terminal write commits the report, memory, latest change and filtered
alerts together. Only committed changes can wake a follower. Notification
policy is independent of fan-out. Silent monitors can feed a reviewer.
The local inbox retains ten alert batches per plan, separately from the
ten most recent run reports. Read receipts advance monotonically through
an existing alert. A later finding stays unread.

Live notices carry counts, a stable ID and an inspection command. Attachment
checks for the most recent eligible unread alert after the thread is ready.
It never acknowledges on behalf of the user. A slow or disconnected client
can inspect the inbox. No notice requests inference or sends content to
external systems.

### Consequences

The implementation remains a Server capability with narrow host adapters.
No new wire variant, plugin format, broker or crate is required. The CLI
and daemon must share both the instance state directory and the database.
Back them up together. Restoring only one can cause missed or repeated
wakeups or an inconsistent read position. The local signal and receipt files
survive removal of a plan. Use fresh IDs and topic names for new workflows.

The reported importance and evidence come from the model. Syntax validation
cannot establish truth or relevance. Reworded findings can cause extra alerts,
and stable keys evicted from the observation window can be reported again.
The [operator guide](../how-to/scout-events.md) documents those limits and
the [process test](../../tests/e2e/schedules.rs) covers an offline signal,
a downstream review, acknowledgement and restart.

[ADR-0019](0019-goal-driven-scouts.md) adds bounded controller decisions
and terminal reports to opt-in recurring plans.
