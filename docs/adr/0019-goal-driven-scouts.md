# ADR-0019 · Goal-driven scouts under host supervision

Accepted 2026-12-24. Extends [ADR-0017](0017-durable-schedules.md)
and [ADR-0018](0018-scout-events-and-findings.md).

## Context

A fixed clock can waste runs on quiet topics. An event graph can route
changes along predefined edges, but only the scout sees whether a particular
claim merits further research. We want it to choose the next topic, pace,
reviewer or stopping point while the owner controls the scope of every run.

## Decision

An optional `[schedules.goal]` gives a tracked recurring plan a finite
set of actions. Its existing `prompt` states the objective. The owner sets
research labels, optional specialist roles, minimum and maximum intervals
and a mandatory attempt budget. Clock and event plans without a goal keep
their existing semantics. Event consumers still need their own trigger and
budget. A change to evidence can wake such a consumer independently.

| Component | Responsibility |
| --- | --- |
| Persistence config | Validate the owner policy, recurring trigger and explicit bounds |
| Model contract in `schedules/goals.rs` | Frame prior evidence, parse strict answers and validate the action against the candidate memory |
| Schedule ledger | Consume one claim, preserve its focus, commit evidence, decide the deadline and record completion |
| Registry | Revalidate the installed role, session, exact owner plan and live grants after queueing |
| Agent runtime | Own child admission, cancellation, accounting and enforcement of the parent's read-only grant |

Use the original schedule ID and parent session throughout. Each claim
runs one fresh child. A controller proposes exactly one decision with a
progress report and zero or more findings. The report is for the owner.
Only validated selectors and bounded, explicitly untrusted evidence enter
subsequent tasks. There is no model-supplied task body, tool selection,
session ID, new schedule or permission in the decision language.

| Decision | Next claim |
| --- | --- |
| `monitor` | Controller surveys an allowed topic after the selected delay |
| `investigate` | Controller follows a specific known finding in an allowed topic |
| `delegate` | One granted specialist checks one named finding, followed by a controller turn |
| `stop` | Record the final report and clear the deadline |

An investigation or review key must exist after staging the entire batch.
Rejecting the decision discards the staged observations as well. The
specialist may confirm or correct that same key, or return an empty result
to indicate uncertainty. It cannot change another subject or make a
scheduling decision. Store both the original claim and the result so the
controller can distinguish confirmation, correction and an inconclusive
review. A successful review returns control after the minimum interval.

### Authority and accounting

Every claim consumes one attempt before dispatch. A delegation needs three
remaining attempts inclusive of the current turn. This reserves a review
and a return turn. Calls still share the scheduler and parent concurrency
limits. The per-attempt timeout includes waiting for the parent slot.
An attempt can involve multiple provider calls and tool uses. A count
limit does not cap tokens, spending or the work of a separately authorized
downstream plan.

The plan's role list can narrow the server grant. Removing any required
grant blocks the plan, including its downstream dependents. The Agent
runtime invokes the host authorization check **after** acquiring the slot
and before constructing the child. The registry checks the same immutable
plan that produced the dispatch, even if its effective role or prompt
differs for a review. Trust, selected tools and live parent policy remain
independent checks. A research label scopes the task semantically.
Enforce network access separately in the relevant tools and host.

### Persistence and recovery

The durable identity includes a digest of the owner prompt, the policy and
the attempt cap. This avoids persisting a second copy of the prompt in the
ledger. The digest is an equality check. Child transcripts may still
contain the objective. Changing the objective, policy or cap requires a new
ID. Pause, notification preference and timeout remain live controls.

The newest settled controller decision is the only pending instruction.
Its successor claims that focus before making a call. A settlement,
including recovery of an interrupted claim, supersedes that instruction.
There is no independent queue to replay. Derive and validate the next
deadline from the last settlement and selected delay. Failures resume the
controller at the owner's base interval if any budget remains. Ordinary
fixed clocks retain their original phase.

A valid stop or the last claim ends the goal in the same conditional write
as evidence, history and any filtered alert. The owner can see the most
recent valid controller report and its attempt number. If no report was
valid, completion still records the reason. No extra inference is needed.
Completion and findings share one receipt. A completion alone cannot wake
a change subscriber. Silent plans remain silent. Live and reconnect
notifications carry only metadata.

## Alternatives and consequences

A recursive spawning tool would let a child spend beyond the original
claim and would need its own recovery protocol. A graph of independent
schedules per review would split the budget and require correlating
responses. A separate planner service would add another lifecycle and
storage boundary for one host. Keep this bounded transition in Server.
The Agent exposes only the admission check. A separate crate or a new
wire protocol would be justified by another consumer of these semantics.

The design deliberately serializes one goal. Run multiple goals for
parallel research with independent limits. Model output can still be
wrong or omit relevant evidence. A validated source URL proves only
syntactic validity. See the [operator guide](../how-to/goal-scouts.md),
[transition tests](../../src/schedules/tests/goal.rs) and
[isolated process test](../../tests/e2e/schedules.rs).

[ADR-0020](0020-scout-teams.md) adds independent domain surveys and
shared allocation for a finite campaign under one schedule.
