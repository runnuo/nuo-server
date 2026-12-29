# ADR-0022 · Evidence-based planning within a patrol

Accepted 2026-12-24. Extends [ADR-0021](0021-scout-patrols.md).
[ADR-0023](0023-scout-governance.md) adds an optional owner policy for
acting on scope recommendations at cycle boundaries.

## Context

A fixed roster already has independent surveys, bounded review, a report
and a durable clock. A long investigation also needs a way to shift its
attention when something changes, revisit uncovered topics and avoid
spending the entire allowance on repeated failures. Suggestions for a
different roster require a separate decision by the owner.

## Decision

An optional `[schedules.team.patrol.planning]` table authorizes the host
to vary the next delay between explicit bounds and select research
priorities within the current domains. It participates in the schedule
identity. Existing patrols keep their clock and report contract.

| Component | Responsibility |
| --- | --- |
| Persistence configuration | Check the interval bounds against the existing base and include the policy in the roster identity |
| Report contract | Parse a bounded list of typed recommendations alongside the report |
| Board and knowledge | Identify the actual supporters of accepted evidence and expose the subset visible to the reporter |
| Planning policy | Derive coverage metrics, evidence gaps, eligible recommendations, survey priorities and a delay |
| Patrol ledger | Retain cycle decisions, validate the clock chain and recover the same work from the preceding checkpoint |

### One decision per closed cycle

Use the existing synthesis turn. A report alone remains valid. An optional
array contains up to three recommendations, with at most one scope
recommendation and one focus per source domain. A rationale is at most
384 UTF-8 bytes. Unknown or duplicate fields, invalid domains and invalid
shapes fail the report. Record only recommendations that pass the host's
evidence checks and count unsupported ones as dismissed in the decision.

* A focus must refer to a conclusion visible in the synthesis context
  and supported by the named domain's exact summary and URL.
* Adding a domain requires a new label and a visible accepted subject.
  Merging domains requires both to support the same visible conclusion.
  Retirement requires two consecutive successful empty initial surveys
  and no current accepted evidence contributed by that domain.
* Only a focus can affect an assignment. Scope recommendations remain
  available for owner review. The role catalog, domains, objective,
  grants, attempt ceilings and cost thresholds stay under owner control.

Use the same deterministic projection when constructing the report
prompt and checking proposal eligibility. A key preserved solely to show
an omitted subject confers no authority. Rationale text never enters a
future model request. A future survey receives a framed, untrusted key
only when the domain still owns the evidence and the claim is current
at dispatch. Reviewer-only corrections stay on the shared board.

### Feedback and allocation

A decision records emerging keys, single-domain conclusions, remaining
disputes, reviewed subjects, failed checks and unfunded leads. Plan one
priority within each domain's initial survey. Prefer a supported focus,
then an important change, a deferred lead, a single-domain conclusion
and a new subject. Break ties by least recent selection over ten closed
cycles, then by stable key. Missing, empty and contradicted observations
have distinct host-authored guidance.

Count coverage, matching observations, independently confirmed claims
and contradicted summaries per initial survey. Rolling counters come
from the retained cycle summaries. Independent checks do not grade
themselves. Prefer fewer failures and contradictions after votes and
workload when selecting a follow-up domain. Contribution scores and
stable labels break further ties. Every domain retains its initial slot.
Independent checks deferred across cycles gain precedence over questions
that recently received a review. This bounds the influence of older
failure history and prevents repeated claims from monopolizing a slot.

### Time and recovery

Select the maximum interval after a failed survey, check or report, or
a spending stop. Otherwise select the minimum for a high-priority change
or a newly unresolved subject. A quiet cycle with no changes, deferred
leads or open disputes uses the maximum. Other cycles use the base.
The next deadline is the settlement instant plus that interval. The
lifetime attempt and financial limits still decide whether any successor
is permitted. No additional model call is required to plan.

For adaptive patrols, use settled observation times for evidence age
and independent verification. Rebuild the board with the latest settled
observation available at the allocation boundary. A pause cannot turn
the start of an old wave into the date of a fresh review. In every
patrol, a monetary cutoff before coverage completes can quarantine a
challenged prior claim without publishing the partial wave.

The current decision is a deterministic projection of the pre-cycle
checkpoint and settled log. It is included in the cycle summary at the
next rollover. Validate retained decisions, coverage bounds, focus
ownership and the exact deadline chain before scheduling work. The
fixed and adaptive modes share the SQLite row, serialized worker and
existing admission checks. No new process, crate or plugin ABI is needed.

## Alternatives and consequences

A separate planner agent would spend another attempt and require
additional prompt, authority and recovery rules. Allowing a model to
change its own roster or budget would put model-generated evidence on
the configuration path. Limiting the model to advisory proposals keeps
clock selection, execution and replay deterministic.

The policy can miss semantic duplicates expressed under different keys.
Agreement counts cannot guarantee truth, and two roles can share the
same provider. The owner still reviews sources and decides on scope
changes. See the [operator guide](../how-to/scout-planning.md),
[policy tests](../../src/schedules/team/tests/planning.rs),
[timing tests](../../src/schedules/team/tests/timing.rs) and
[daemon tests](../../tests/e2e/schedules.rs).
