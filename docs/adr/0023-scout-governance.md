# ADR-0023 · Owner control of scout roster changes

Accepted 2026-12-24. Extends [ADR-0022](0022-scout-planning.md).

## Context

A recurring investigation can outgrow its initial assignments. A reviewer
can identify a coverage gap or repeated empty surveys. The host needs to
act on selected recommendations without resetting the investigation's
clock, spending, evidence or grants. An owner may be offline when a
report arrives or may revoke a decision before the next cycle.

## Decision

Enable roster changes only for a planning patrol that has an explicit
`[schedules.team.governance]` policy. Existing plans retain their
advisory behavior. The initial scouts, candidate assignments, automatic
approval list, objective and budgets remain part of the plan identity.
The active assignments, merge mappings, revision, vetoes and one
reversible change belong to the schedule ledger.

| Component | Responsibility |
| --- | --- |
| [Configuration](../../crates/nuo-persistence/src/config/schedules.rs) | Validate up to eight distinct candidates outside the initial roster. Each reuses an initial scout role. Limit automatic additions to a subset of candidates. |
| [Planner](../../src/schedules/team/planning.rs) | Ground recommendations in visible accepted findings and record independent survey support and verification times. |
| [Owner CLI](../../src/schedules/view.rs) | Read the current review and record decisions in a private, bounded [ballot](../../src/schedules/signals/ballots.rs). |
| [Roster rules](../../src/schedules/team/governance.rs) | Resolve a preview or seal one transition from the same decision, policy, votes and time. |
| [Worker](../../src/schedules/team/worker.rs) | Recheck admission, then commit the roster and first claim together using the existing schedule writer. |
| [Patrol archive](../../src/schedules/team/patrol.rs) | Check retained transitions in reverse order against the assignments used for each cycle. Retain cumulative usage and survey counters. |

### Decision window

A completed cycle with a successor opens a review window. Bind each
reference to the plan, parent, cycle, final attempt, roster revision
and complete proposal. An owner can approve, reject or revoke while
the plan is paused. A previous cycle's votes cannot approve a new
proposal. Unknown references fail at the CLI. The worker ignores
obsolete entries when resolving the current ballot.

Allow at most one change per cycle. A reversal and a new explicit
approval are mutually exclusive. Either takes precedence over automatic
selection. Unselected pending proposals expire on rollover. The active
roster must contain two through eight domains. Its initial surveys and
report must fit the cycle ceiling and remaining lifetime attempts.
Financial thresholds and admission rules continue to apply at dispatch.

An empty automatic list is the default. Only additions are eligible for
automatic approval. Choose the first eligible candidate in report order.
Two distinct domains must have provided the accepted key, summary and
URL in this cycle's initial surveys. Follow-ups already saw shared
evidence and cannot supply the second observation. A degraded cycle
disqualifies all automatic additions. Check freshness at the later of
the next deadline and preview time, then check again at actual dispatch.
Manual approval can authorize a grounded recommendation that lacks this
extra support. The owner remains responsible for evaluating its sources.

Rejecting or revoking an addition, undoing it, merging a domain away or
retiring it prevents automatic readmission. A later explicit approval of
an eligible candidate clears that veto. Undo restores the previous roster
and mappings at a subsequent boundary. It retains spending, observations
and quality history. A newer change replaces the undo record.

### Durability and recovery

Serialize the CLI's read and atomic ballot replacement with the worker's
rollover using the same local file lock. A vote stores only a reference
and a decision. The worker waits for the lock before checking the current
grants, and holds it through the first claim's SQLite compare-and-swap.
It releases the lock before contacting the provider. A crash before the
commit leaves the decision available for the next attempt. A crash after
the commit recovers the in-flight claim under the new roster.

Preserve original evidence attribution. Merge forwards the source's
bounded historical context to the target and flattens earlier mappings.
Removing that target drops its inherited routes. Explicit readmission
of a candidate ends forwarding from that source. Retired domains keep
their accumulated counters. Only the last ten cycle summaries affect
recent quality. Older work remains in lifetime totals. Replay checks
retained receipts, first-claim timing, assignment membership and counter
bounds. Evicted observations cannot be reconstructed from totals.

## Alternatives and consequences

Rewriting the configuration at runtime would blur ownership of grants
and collide with plan identity checks. Starting a new schedule for every
roster change would also restart spending allowances. A second daemon,
plugin contract or crate would need a new coordination mechanism around
the same writer. Keeping resolution in the schedule module preserves
the existing process, role catalog, spawn grants and failure boundary.

An automatic match records agreement between assignments. They may use
the same model and the same inaccurate source. Local file permissions
define the owner boundary. This mechanism provides no remote voting,
multi-user authorization or permanent audit log.

See the [operator guide](../how-to/scout-governance.md),
[transition tests](../../src/schedules/team/tests/governance.rs),
[eligibility tests](../../src/schedules/team/tests/eligibility.rs),
[revocation test](../../src/schedules/team/tests/revocation.rs) and
[daemon tests](../../tests/e2e/schedules.rs).
