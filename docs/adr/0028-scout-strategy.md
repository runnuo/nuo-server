# ADR-0028 · Milestones and shared research budgets

Accepted 2026-12-25. Extends [ADR-0027](0027-scout-agenda.md) and
[ADR-0026](0026-scout-learning.md).

## Context

An agenda bounds the work on one question. A team can still spend its
entire exploration allowance on a succession of related questions.
The owner may care more about compiler compatibility than packaging
changes, and can specify what would count as a useful answer to each.
The team needs a way to recognize those outcomes, investigate gaps and
change direction when an investigation fails.

## Decision

Enable an optional `team.strategy` on an agenda patrol. Keep the
[policy](../../crates/nuo-persistence/src/config/schedules.rs) in the
owner's schedule and the [allocation and review](../../src/schedules/team/strategy.rs)
inside the existing patrol reducer. Omitting the policy preserves the
ordinary report contract, serialized team policy and selection order.
Changing the strategy changes the plan identity.

### Responsibility for the objective

The owner sets the overall prompt, one to eight milestones and the
lifetime probe allowance. Each milestone identifies an initial domain,
an objective small enough for a single verifiable finding and a relative
weight. The host supplies a scout with research gaps for its own domain.
At synthesis the reviewer can turn unfinished milestones into specific
questions. A question names one configured milestone. The host checks
that the milestone's domain directly supported at least one of its two
local conclusions in this cycle's initial survey.

The model cannot create a milestone, change its weight, transfer an
approval, choose a role or raise a limit. Approval follows the existing
agenda rules. Scope duplicate detection to the milestone and the
unordered pair of normalized statements. One pair can inform separate
objectives. Rephrasing a question within one objective cannot renew its
allowance. The assigned domain leads the investigation. Retries alternate
between the two original supporting domains.

### Allocation and review

Regular surveys, conflict resolution and rechecks take precedence.
At most one investigation can use a cycle's remaining exploration slot.
Consider only authorized questions with current supporting evidence,
eligible domains and an unmet objective.

1. If the latest probe yielded no verified answer, give other eligible
   milestones the next opportunity. A lone eligible milestone may retry.
2. Minimize `(previous probes on this milestone + 1) / weight`. Scale by
   840, the least common multiple of the permitted weights, to compare
   exact integers. Prefer fewer previous probes on a tie.
3. Within a tie use the ordinary agenda order, including feedback and
   evidence quality when learning is enabled.

A weight is a preference for scarce opportunities. It reserves no funds.
Each probe costs one unit of the strategy's allowance. Its independent
review uses a normal patrol attempt. An interruption, an empty response
or a failed check still spends the probe. Treat the remaining lifetime
attempts as a separate constraint. If even the smallest possible future
roster cannot fit surveys, a probe, a review and a report, stop seeking
approvals. Actual allocation still checks the live roster, mandatory
work and financial limits.

The scout and independent reviewer receive both the concrete question
and the milestone objective as untrusted data. The reviewer must confirm
a direct, sufficient answer that advances the overall objective. The
host requires an exact matching new finding. A positive assessment
closes competing questions for that milestone. Semantic adequacy remains
a reviewer judgment. A human can inspect and challenge the cited result.

Reassess at each cycle close. A missing, changed, expired, disputed or
irrelevant answer leaves a gap. The team can seek fresh questions within
the original budget. Restoring a valid answer temporarily blocks later
questions for the same milestone. Keep an explicit stop in force across
such changes. Record counts of current, stale and disputed claims and
distinct normalized citation hosts in the live domain view. Coverage
helps guide surveys. It cannot prove the objective is satisfied.

### Accounting and recovery

Persist a bounded sequence of charges in the patrol checkpoint. Each
entry contains a cycle, question identity, milestone and optional
fingerprint of the verified finding. At most 64 charges survive, even
when work extends beyond the ten-cycle agenda history. The in-flight
claim appears once in the live view. The ordinary settlement fold moves
it into the checkpoint at rollover. No independent writer can reserve
or refund a probe.

Each retained round records its assessment, spending and a fingerprint
covering the charge prefix at that point. On replay check the prefix,
ordering, identifiers, configured limits and correspondence to the
retained exploration receipts. An old notification preference can change
independently of an issue's authority. Validate existing agenda identifiers
against their possible creation preferences to preserve old ballots.
Fingerprints detect inconsistency and do not authenticate local storage.

### Alternatives and consequences

* A separate planner role, crate or queue would introduce another point
  of admission, persistence and recovery for the same scheduled work.
  This policy has one consumer and uses the existing claim boundary.
* Fixed sub-budgets can strand capacity when one milestone lacks
  evidence. Weighted selection keeps those opportunities available.
* Automatically inferring success from a key, a high priority label or
  the number of sources would let unreviewed evidence close a goal.
  The independent check and the exact version requirement are stricter.
  A later recheck can invalidate that version even if the wording stays
  the same.
* A model-generated goal hierarchy could drift beyond the owner's
  objective. Owners retain acceptance criteria. Teams choose the
  research questions that can meet them.

See the [strategy guide](../how-to/scout-strategy.md) and
[paused example](../examples/scouts/exploration.toml).
