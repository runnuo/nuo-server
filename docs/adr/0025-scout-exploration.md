# ADR-0025 · Bounded exploration and sharing between patrols

Accepted 2026-12-25. Extends [ADR-0021](0021-scout-patrols.md),
[ADR-0022](0022-scout-planning.md) and [ADR-0024](0024-scout-citations.md).

## Context

A patrol can resolve a disagreement or follow a nominated key. A related
question on a different source may deserve its own key. A second team
might also benefit from a discovery while investigating a separate
objective. Both cases require limits on who can dispatch work, what counts
as new evidence and how long that evidence can travel.

## Decision

Keep the policy in the Server's [team scheduler](../../src/schedules/team/mod.rs).
The existing ledger already owns admission, recovery, costs and the cycle
boundary. The [configuration](../../crates/nuo-persistence/src/config/schedules.rs)
enables exploration explicitly on an adaptive patrol. Its settings form
part of the schedule identity. Roles, Web tools, spawn grants, roster
governance and the child runtime keep their existing responsibilities.

### Admission and evidence

1. Fund the full survey wave, checks and follow-ups first. Skip exploration
   after failed work, a dismissed nomination or an unresolved subject.
   Require three remaining attempts under the cycle and lifetime limits.
   Allocate at most one exploration, an optional independent review and
   the usual report. Each child has its own ordinary claim and meter.
   Spending limits can still interrupt this sequence.
2. Derive [topics](../../src/schedules/team/exploration.rs) from fresh
   accepted evidence with an active domain or explicit roster merge.
   Group keys by whitespace-normalized summary. Prefer the least recently
   explored topic. Break ties by shared origin, priority and stable key.
   A local topic takes precedence over a shared copy of the same summary.
   Route a shared clue to the subscriber's first active domain.
3. Offer one finding as untrusted data. Require a new key, a different
   normalized statement and a different source page relative to that
   clue, the current observations and retained facts. Compare pages
   without fragments, host case, a terminal DNS dot or default port.
   Preserve query strings and path case. Reject duplicates before paying
   for review.
4. An independent reviewer receives only the candidate and the owner's
   objective. Require exact agreement on key, normalized summary and URL.
   Until then the candidate contributes nothing to reports, knowledge,
   changes or alerts. A verified discovery may seed later research.
   Neither exploration nor review earns an independent survey vote for
   [automatic roster changes](0023-scout-governance.md).

### Retention and sharing

Use the existing 64-fact store and ten-cycle history. A receipt records
the selected key, domain, timestamps, content digests, origin when shared,
outcome and any verified discovery. A topic goes dormant after the owner's
configured number of consecutive attempts with no verified gain. Only
retained attempts contribute. Expired evidence drops out and unproductive
attempts eventually age out. The CLI exposes attempts and confirmations
separately so operators can evaluate the use of spare budget.

[Sharing](../../src/schedules/team/sharing.rs) requires a publishing patrol
and a subscriber naming that publisher in the same durable parent session.
Reject dependency cycles. A read never wakes either patrol. Only successful
cycles can publish. Bind the original review time and exact content to
the current knowledge entry. Enforce both freshness limits. An intervening
challenge, eviction or later verification timestamp ends eligibility.
A later single-domain survey cannot renew an old receipt.

Read the publisher from the committed ledger, check both plans and grants
around that read, and check the selected evidence again after waiting for
a child slot. A failed initial read leaves local work available. A stale
or revoked claim consumes its reserved attempt without delivering the
clue. Replay validates the selected metadata at claim time without
reopening the publisher. The subscriber stores no upstream report,
objective or transcript in the selection record. The running scout sees
the selected finding and may repeat its text in its own output.

## Alternatives and consequences

A new role would couple scheduling policy to a permission template.
A separate crate, durable topic queue or event broker would introduce a
second state lifecycle and recovery boundary for one optional pair of
claims. Revisit that choice if independent consumers require long-lived
subscriptions or multiple publishers.

The rule measures observable novelty. Paraphrases, URL aliases and
shared publishers can still appear distinct. Agreement by two roles
cannot establish truth or guarantee independent retrieval. A strict
match can drop useful corrections. Owners can inspect the source and
adjust the research objective. Revocation affects future dispatch and
cannot recall evidence a running child already received.

See the [operator guide](../how-to/scout-exploration.md),
[replay and sharing tests](../../src/schedules/team/tests/exploration.rs),
[daemon tests](../../tests/e2e/schedules/exploration.rs) and
[Web integration tests](../../tests/e2e/schedules/web.rs).
