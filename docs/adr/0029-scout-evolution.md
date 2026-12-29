# ADR-0029 · Owner-approved changes to scout milestones

Accepted 2026-12-25. Extends [ADR-0028](0028-scout-strategy.md) and
[ADR-0027](0027-scout-agenda.md).

## Context

A patrol may discover that a planned check requires two independent
answers, or that two work streams have converged on the same question.
A fixed strategy leaves the reviewer unable to express that discovery.
Editing a running schedule would also change the identity used to verify
its past claims. We need to preserve the meaning and cost of every
investigation when the owner changes the milestones.

## Decision

Enable revisions explicitly through `team.strategy.evolution`. The
owner can leave the table out to keep a fixed strategy and its existing
report contract. The [patrol](../../src/schedules/team/patrol.rs) owns
the cycle boundary, evidence and attempt accounting. Keep the
[revision logic](../../src/schedules/team/evolution.rs) inside that
boundary. A separate service or crate would have to reconstruct the
same checkpoint and coordinate writes with the scheduler. There is no
second writer, plugin interface or spawn capability to grant here.

### Proposal and authority

Synthesis receives the active milestones, local evidence coverage across
eligible domains, the IDs already used and a bounded summary of previous
changes. A reviewer can propose one addition, split, merge or retirement
in its usual report. Questions in that report still refer to the current
strategy. The host checks two distinct, visible conclusions against the
local facts and their exact support from two different survey domains.
Every new target must be covered by one of those domains and belong to
the original roster. The owner assesses relevance to the overall goal
and whether a split or merge preserves intent. A structural check cannot
make that judgment.

Only the owner can approve a revision. Agenda auto-start and roster
automation confer no authority over milestones. Bind the decision to
the schedule, strategy, previous change, cycle, final attempt, time,
proposal and supporting evidence versions. The owner can replace or
clear a pending decision until the next cycle starts. An unanswered
proposal expires at that boundary. A later proposal needs a new decision.

### One durable transition

The worker holds the existing ballot lock through the commit of the
first survey claim. Apply feedback and resolve the roster first, check
the approved revision against that result, then decide which questions
can start. The owner previews use the same transition on a private copy.
A delayed claim checks freshness and eligibility again. Evidence that
has become stale, disputed or irrelevant blocks application. The server
also checks the domains still available to perform the work.

New targets require a remaining probe and enough attempts for a survey
and report followed by at least one investigation cycle with independent
verification. This is a lower bound. Conflicts, roster changes, monetary
limits and competing investigations may consume those attempts. No
attempts are reserved. Retirement can proceed without a future probe.
Retiring every milestone puts the strategy on hold while scheduled
surveys can continue.

### History and limits

Keep the configured strategy immutable. Append applied changes to the
patrol checkpoint, independently of rolling reports. Each retained cycle
records a digest covering the change history at its boundary and the
fate of its proposal, if any. Validate the chain and resolve questions, answers and
probe charges against the milestones in effect at the time of the work.
A change after cycle N first affects claims in cycle N+1. The digest
detects inconsistency during replay. The local database and ballot
directory remain trusted owner storage.

Limit active milestones to eight and applied changes to the configured
lifetime allowance, eight by default and at most sixteen. Reserve all
previous IDs and whitespace-normalized objectives. Removing a milestone
supersedes its open questions. Completed work and charges stay attached
to the original ID. No revision can change the goal, tools, roles, roster,
schedule, attempt limits, spending limits or shared probe allowance.

## Consequences

A revision costs no additional model call. It requires timely review,
and a new target cannot immediately start an investigation. An owner
can pause the schedule to review evidence. The bounded history avoids
unbounded checkpoint growth and keeps earlier approvals interpretable
after old reports expire. Exact objective matching does not catch
paraphrases. The owner still needs to check for duplicate work.

See [Review changes to scout milestones](../how-to/scout-evolution.md)
for the workflow and [replay tests](../../src/schedules/team/tests/evolution.rs)
for examples of expiry, roster changes and shared accounting.
