# ADR-0020 · Multi-domain scout teams with one attempt budget

Accepted 2026-12-24. Extends [ADR-0017](0017-durable-schedules.md),
[ADR-0018](0018-scout-events-and-findings.md) and
[ADR-0019](0019-goal-driven-scouts.md).

## Context

Several scouts researching the same objective need independent initial
observations, a way to share a lead and a rule for spending the remaining
attempts. A fast response should never displace a competing claim before
other domains can report. The owner must be able to inspect disagreement
even when a reviewer fails or the budget runs out.

## Decision

An optional `[schedules.team]` describes one finite campaign in one durable
parent thread. Its owner declares two to eight domain assignments, a
different read-only reviewer role, an objective and a shared limit of up
to 32 attempts. The same role template can staff different domains. Each
assignment gets a fresh child, identified within the team by its domain.
A trigger time is optional. A recurring controller, a signal consumer and
a team have different scheduling semantics, so configuration selects one.

| Component | Responsibility |
| --- | --- |
| Persistence configuration | Validate the roster, reviewer separation, trigger and budget |
| Schedule worker | Acquire capacity, claim a turn, supervise the child and serialize writes |
| Team contract | Parse phase-specific answers and frame untrusted evidence |
| Team board | Reduce ordered observations, group claims, rank checks and produce bounded views |
| Existing registry and Agent runtime | Recheck live authority and enforce parent admission and child capabilities |

A domain label directs research. The tools and host govern resource
access. The reviewer has an independent assignment and a different role.
Two roles may still use the same model, provider and primary source.

### State transitions

1. Launch one survey per domain, in configuration order, as the shared
   scheduler slots and parent admission allow. Each survey sees its own
   assignment and the allowed domain labels. It can return up to three
   findings and nominate one target domain per reported key.
2. Wait for every survey to settle. Reduce claims in dispatch order.
   A stable key identifies one subject. Equal whitespace-normalized
   summaries from different domains corroborate each other, including
   when source URLs differ. Retain all source claims. A different summary
   raises a dispute, even when the difference is merely phrasing.
3. With at least two attempts left, fund the highest-ranked check. A
   dispute takes precedence over an ordinary lead. Break ties by highest
   priority, total nominations and key. Choose a follow-up domain by votes,
   fewer previous assignments and lexical order. A failed assignment
   consumes its place. Recompute after each check so new contradictions
   can receive independent review before other leads.
4. Each subject gets at most one ordinary follow-up and one independent
   review. A pre-existing dispute skips the ordinary follow-up. Either
   check accepts only the assigned key or an empty result. A reviewer can
   resolve a dispute with a sourced conclusion. An empty, malformed or
   failed review leaves it disputed. No child can nominate more work in
   this phase.
5. Spend the reserved final attempt on synthesis as soon as no eligible
   work remains or only one attempt is left. Preserve deferred keys.
   A failed report leaves the board available with a terminal failure
   reason. Synthesis cannot change the evidence or extend the campaign.

The budget pays for claims including timeouts, cancellations and
interrupted attempts. It does not price provider retries or tool calls.
The deterministic allocation avoids an extra planner call. The initial
barrier can wait for a slow scout until its timeout. Subsequent checks
are serial so an emerging dispute can change the next allocation.

### Persistence and authority

Keep one conditional SQLite row under the existing schedule ID. Each
turn has one immutable assignment and at most one settlement. Claim it
before polling the executor. The worker holds the only mutable cursor
and can supervise concurrent children without keeping a database
transaction open. Changes to the original objective, roster, budget or
other identity fields require a fresh ID. Disabling the plan or revoking
any required role stops admission and cancels active children.

The ordered log is bounded by the shared attempt limit. Reconstruct the
board from validated turns instead of maintaining a separate mutable
queue, per-agent balance or distributed lock. On load, replay the
allocation function over each prefix and validate the terminal projections.
The same replay tests permissions on domain nominations and scope of
answers. Recovery marks all unconfirmed claims interrupted together.
Already settled evidence survives. A stale result loses its conditional
write. No crashed request is issued a second time. These are the same
single-host durability assumptions as ADR-0017.

### Evidence and delivery

Pass only relevant findings to a check. Keep evidence in escaped,
untrusted JSON. The report receives coverage, subject status, deferred
keys and up to 32 KiB of framed JSON content, including conflicting
accounts in pairs when space permits. Indicate omissions. No earlier
model report, arbitrary proposal text or executor error becomes an
instruction.

A single terminal write publishes a bounded change set and at most one
alert under the existing notification policy. Only uncontested or
independently resolved conclusions enter the change set. Select up to
12 whole findings within 12 KiB after escaping. A silent team can feed
a separately budgeted subscriber. Live and reconnect hints carry only
metadata. The local owner can inspect all subjects and turn outcomes,
including when the final report is unavailable.

## Alternatives and consequences

The [live collaboration fabric](0016-agent-collaboration.md) uses volatile
peer membership, mailboxes and boards. Scheduled children can finish
before their peers start. A durable schedule owns the work across those
lifetimes. Linking independent schedules would require atomic transfers
between several budgets, evidence stores and wakeup cursors. Keeping one
owner and one row avoids that coordination. The Server already owns the
required execution and storage interfaces. This decision introduces no
new crate, transport or plugin ABI.

This campaign supports bounded parallel research and supervised review.
It does not provide distributed ownership, open enrollment, semantic
inference of equivalent subjects or proof of truth. The
[operator guide](../how-to/scout-teams.md), [allocation and recovery
tests](../../src/schedules/team/tests.rs) and
[daemon tests](../../tests/e2e/schedules.rs) define the observable behavior.

[ADR-0021](0021-scout-patrols.md) adds an opt-in recurring policy to this
one-shot team contract.
