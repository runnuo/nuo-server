# ADR-0030 · Evaluating changes to scout milestones

Accepted 2026-12-25. Extends [ADR-0029](0029-scout-evolution.md),
[ADR-0028](0028-scout-strategy.md) and [ADR-0026](0026-scout-learning.md).

## Context

A probe can find a verified answer that is later corrected. A sound
decision can also lead to an empty investigation. Treating all misses as
strategic mistakes would confuse the quality of a decision with the
availability of evidence. Historical counts alone would keep awarding
credit after a correction. Charging a whole patrol to a milestone would
include other scouts' work.

## Decision

Compute [evaluations](../../src/schedules/team/evaluation.rs) from
the bounded revision log, the lifetime charges and the current local
evidence. Store only information that cannot be derived later. The
scheduler already owns the atomic claim, settlement and review
boundaries. A second database or worker would introduce synchronization
and recovery work without improving the evidence.

### Attribution

A probe belongs to the unique milestone ID on its charge. Attribute a
milestone to the change that introduced it, or to the initial strategy.
A split creates two separate targets. A merge creates one. Removing
a target keeps its result and spending in the original group. A
retirement creates no targets and has no completion rate. The removed
targets are available for inspection. No savings can be established
without an observable alternative.

Keep a count of independently verified discoveries for each target.
Assess completion from the latest verified answer's exact version,
including the source, statement and verification time. A later correction
or challenge can remove current credit. Feedback attached to a replacement
cannot change the assessment of the earlier answer. A target removed
after cycle N freezes its standing at the first claim of N+1, after
feedback and before the new surveys. Bind the removal snapshot to the
revision history.

The denominator for the completion rate is every target introduced by
the selected changes, including untried and retired targets. The numerator
counts targets satisfied at evaluation or at removal. Return a null
rate with an empty denominator or unknown historical standings. Report
untried, unanswered and lost credit separately. The current strategy
still uses only active milestones for dispatch.

### Direct cost

Extend [probe charges](../../src/schedules/team/strategy.rs) on
revision-enabled patrols with the probe outcome, one or two attempts
and their metered usage. Include only the investigation and its adjacent
independent review. Surveys, other checks and synthesis remain patrol
expenses. A claim consumes a probe immediately. While the cycle is open
the owner sees it as pending. Only settlement contributes to evaluated
cost and yield. The synthesis brief may project settled turns on a
temporary copy.

Validate measurements against the receipt, cycle usage, lifetime totals
and review digest. Preserve legacy serialized charges and change digests.
A missing measurement leaves known subtotals intact and marks usage
incomplete. The attempt total is null if some historical attempt counts
are unavailable. Never estimate missing amounts from unrelated work.
An old removed target with a verified answer and no removal snapshot
has unknown standing. Work that never produced any answer remains
identifiable from the charges alone.

### Owner judgment

An owner can mark an applied change helpful or a mistake and can withdraw
that assessment. The assessment uses the exact applied reference and
lives in a separate bounded map under the existing
[ballot lock](../../src/schedules/signals/ballots.rs). It remains editable
when the patrol is paused or out of attempts. The owner view reads the
latest assessments. At first claim the worker captures them in applied
revision order and binds that snapshot to the cycle review. Later edits
cannot rewrite past reviews or change approval references.

Calculate the mistake rate over assessed changes only. An unrated change
has no vote. No automated inference converts missing evidence, cost or
a target's status into a verdict. The synthesis reviewer receives the
owner's assessments and compact outcome history as data. This grants
no authority, cannot modify dispatch weights or limits, and never
approves another revision.

## Consequences

The evaluation is available for every patrol with revisions enabled,
without a new setting, model call or external data source. Past returns
and explicit owner judgment can guide a new proposal. The measures
describe this patrol's observed results. They cannot establish causal
benefit, validate the owner's judgment or establish that the same
decision will work in another domain.

See the [owner guide](../how-to/scout-evaluation.md), the
[replay and accounting tests](../../src/schedules/team/tests/evaluation.rs)
and [CLI tests](../../tests/e2e/schedules/evolution.rs).
