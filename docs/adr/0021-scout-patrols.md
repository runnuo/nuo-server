# ADR-0021 · Recurring scout teams and evidence rechecks

Accepted 2026-12-24. Extends [ADR-0020](0020-scout-teams.md) and the
[durable scheduler](0017-durable-schedules.md).

## Context

A research team that checks the same subjects over time needs a record
of previous claims, unresolved conflicts and spending. Repeating the
last report risks repeating unsupported conclusions. Daily observation of
a claim can also mask how long it has gone without independent review.

## Decision

Opt in with an explicit `team.patrol` policy and a fixed `every_secs`
clock. The schedule owns the roster, authority, objective, knowledge and
lifetime budget. Each assignment uses a fresh child. Existing one-shot
teams keep their configuration and ledger format.

| Layer | Responsibility |
| --- | --- |
| Persistence configuration | Validate clock, roster, attempt ceilings and optional monetary thresholds |
| Scheduler and team state | Serialize claims and settlements, preserve the clock, enforce both budgets and derive the next assignment |
| Board and knowledge | Reconcile scoped observations, age prior evidence, retain disputes, rank checks and produce bounded changes |
| Registry and Agent | Revalidate grants and parent admission, pin a route for each metered child and observe its provider requests |

### Clock and recovery

The first due time anchors the series. After a cycle closes, select the
first slot strictly after its finish time. A late wake runs at most one
cycle immediately. A cycle never overlaps its successor.

The durable row contains a checkpoint as of the start of the active
cycle and that cycle's ordered claims and settlements. Replay uses the
same history, clock and scores as the original allocation. The closing
write includes publication, the receipt and the next deadline. The first
claim of the next cycle folds the finished log into the checkpoint and
replaces it atomically. A crash leaves either state recoverable by the
existing compare-and-swap protocol. Unknown outcomes spend their
attempt. Recovery never sends the same claim again.

Attempts have lifetime numbers. Keep ten completed cycle summaries and
expire their alerts together. Older reports cannot be recovered through
a newer receipt. Cumulative usage and the latest change survive report
eviction. Check the retained cycle chain, original evidence, published
change and notification fingerprints while loading the row. These
consistency checks assume the same trusted local storage as the scheduler.

### Allocation and evidence

* Each cycle reserves one survey per domain and one report. Stop when
  the lifetime allowance cannot cover this minimum. Extra attempts fund
  independent reviews before ordinary follow-ups. Competing current
  claims take precedence. Among equal review classes, prefer the least
  recently checked subject. Each key gets at most one review per cycle.
* History contains 64 accepted keys with the previous distinct version,
  plus 24 unresolved pairs. Evict the least recently observed entries.
  A finding is identified by its stable key. Changes compare normalized
  summary and source URL. Priority alone does not create a change.
* The initial observation starts the review clock. Only a successful
  independent check resets it. Use the cycle start for evidence age so a
  slow report cannot prolong validity. A challenged summary or expired
  claim requires independent review even when scouts agree today. Retain
  unsuccessful checks as pending. A new disputed subject must also be
  reviewed before later single-source observations can be accepted.
* A domain receives up to 4 KiB of its own prior evidence, escaped and
  framed as untrusted input. Credit and visibility require a matching
  summary and URL. Reviewer-only corrections remain on the shared board.
  Reports and execution errors stay out of later prompts. The report
  context keeps all statuses within 32 KiB, marking evidence omissions.
* Halve prior contribution scores at each completed survey wave and add
  four points per domain supporting a new or changed conclusion. Votes
  and current workload take precedence when selecting a nominated
  domain. Scores break remaining ties before the stable domain label.
* Publish the bounded change set only when the cycle closes. Recheck
  validity before delivery to a late subscriber. The owner retains the
  historical receipt even after an observation expires.

### Spending

`runs_per_cycle` and `max_runs` are hard limits on child attempts.
A child can issue several model requests. The Agent measures requests
at the provider boundary, including retries and auxiliary calls, using
reported tokens and the applicable USD rate. The Server supplies a
snapshot of the active provider so a concurrent model switch cannot
change the route under a metered child. The next child can use the new
route. Existing parent admission and accounting still apply.

Optional cycle and lifetime thresholds use integer billionths of a USD.
Serialize work within a financially limited team and pass the smaller
remaining allowance to each child. A request admitted before settlement
can exceed the threshold. The next request is blocked. This estimate
excludes charges from tools and external services. Missing prices,
unsettled usage or a lost claim halt a financially limited patrol.
A cancelled wait that never reached a provider costs zero. Without a
threshold the patrol can continue with an explicit incomplete estimate.

A cycle-only stop permits the next clock slot. If it cuts short the
initial wave, withhold that partial wave and resume the rotation at the
first uncovered domain next time. Lifetime exhaustion or uncertain cost
takes precedence over a cycle-only stop.

## Alternatives and consequences

Independent timers per domain would require coordinated reservations,
cross-row settlement and a second recovery protocol. Long-lived model
sessions would accumulate unrelated history and entangle capability
lifetimes with the patrol clock. A separate service or crate would
duplicate the scheduler's durable ownership and admission interfaces.
The bounded checkpoint keeps that responsibility in the existing Server
and leaves provider metering reusable in the Agent.

The trade-offs are a bounded historical window, linear replay of at most
32 current claims and reduced concurrency for financially limited teams.
The reviewer can share a model or source with the scouts. Publication
records supported observations and provides no guarantee of factual
accuracy. See the [operator guide](../how-to/scout-patrols.md),
[replay tests](../../src/schedules/team/tests/patrol.rs),
[budget tests](../../src/schedules/team/tests/budget.rs) and
[daemon tests](../../tests/e2e/schedules.rs).

[ADR-0022](0022-scout-planning.md) adds optional adaptive timing and
survey priorities. It also clarifies how partial waves quarantine
challenges to previous evidence.
