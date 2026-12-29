# ADR-0026 · Learning from patrol reviews and owner feedback

Accepted 2026-12-25. Extends [ADR-0022](0022-scout-planning.md),
[ADR-0023](0023-scout-governance.md) and
[ADR-0025](0025-scout-exploration.md).

## Context

A team with one discretionary attempt can investigate only one of
several leads. A high priority label from a scout can reflect urgency,
repetition or a mistaken judgment. The owner can identify useful
directions and question earlier conclusions. Later evidence can also
show that a once accurate statement has changed.

These signals have different meanings. A reviewer can assess a claim,
an owner can express interest, and a planner can measure how often
exploration produces evidence that is still usable. None of these
signals should confer a permission or enlarge a spending allowance.

## Decision

Opt in through `team.patrol.planning.learning`. The default is omitted
from serialization. Existing plans keep their identity and allocation
order. Enabling learning changes plan identity. Keep learning local to
one patrol in the Server, alongside its checkpoint and cycle reduction.
No service, new role, model training, global reputation database or
independent writer is required.

### Review history

Fold [independent review results](../../src/schedules/team/reliability.rs)
at settlement. Group current statements by key and normalized host.
Count a host at most once per key. Skip conflicting statements from
the same host on that key. A successful verdict can confirm or
contradict a current statement. For a previously retained statement
without a fresh claim from that host, record reaffirmation or correction.
A correction can reflect a legitimate change over time. Empty and
failed checks contribute no verdict.

Retain up to 64 hosts for 32 cycles, evicting the least recently
observed first. Each host contributes one positive, negative or neutral
vote per cycle. Confirmation and reaffirmation count as positive,
contradiction as negative, mixed results and historical corrections
as neutral. A net magnitude of two votes gives a one-point adjustment.
Five gives two points. Sparse evidence stays neutral.

### Research priorities

Keep one compact record per attempted exploration for 32 cycles.
Correlate it with the latest ten [cycle receipts](../../src/schedules/team/patrol.rs)
during recovery. A discovery earns current credit only while the same
key, normalized summary, URL and original verification time survive
in fresh, undisputed knowledge. Count the investigation once even when
its result is later superseded, evicted or no longer current.

Compute the direction score as twice the retained discoveries minus
attempts, plus useful results and minus irrelevant results. Clamp to
the range −2 through +2. Combine that score with the host adjustment
within the same bounds. A direct owner preference sets the adjustment
to +3 or −3. An imported clue uses local experience with the topic
alone. There is no cross-team transfer of ratings or host history.

Apply the adjustment to discretionary follow-ups and to the age used
for exploration ordering. A useful finding can guide the next survey
in its own domain. Preserve mandatory coverage, review precedence,
dormancy, stable citation selection, verification rules, existing
roster constraints and all spending limits. Rebuild earlier decisions
from their immutable pre-cycle checkpoint and claim timestamps.

### Owner decisions and correction

The [local CLI](../how-to/scout-learning.md) accepts one of four
labels on an exact reference. Bind it to the plan, parent, objective,
settlement and version of a retained observation. Offer references only
between a settled cycle and the next cycle's first claim. Keep pending
labels and roster votes in separate maps under the same private
[ballot lock](../../src/schedules/signals/ballots.rs). Preserve the
other map on each write. Neither the CLI nor a model writes the ledger.

Apply the matching labels, decide the roster and commit the first
survey in one transition. Repeating a write is idempotent. Stale
references cannot affect a later cycle. Applied preferences follow
the exact content until changed, cleared or evicted. A dispute or
an irrelevant rating blocks automatic admission based on that key.
Explicit roster decisions still use the existing approval checks.

An applied dispute quarantines the finding and requests independent
review even if all surveys repeat it. Withhold the previous conclusion
from downstream change delivery and shared exploration. A conclusive
check can restore or correct it. An inconclusive check leaves it pending
review. Historical reports and alerts remain available to the owner.
Queued feedback has no effect before rollover. Pausing the publisher
suspends new sharing while the owner reviews the evidence.

Carry a transient evidence check on both exploration dispatches and
[`on_change` batches](../../src/schedules/events.rs) from patrols.
Recheck authorization and the selected evidence after the child slot
becomes available. If the selected batch has changed, cancel the claimed
attempt without replay or partial delivery. A new change may trigger a
later attempt under the existing limits.

## Alternatives and consequences

An unbounded history would retain stale judgments and increase replay
cost. A global source score could expose the interests of other sessions
and conflate unrelated subjects. Updating scores in a second process
would require coordination across two commit boundaries. The existing
ledger and a bounded, inspectable window keep the decisions reproducible.

Two roles can use the same model, and different hosts can repeat the
same error. A score measures agreement with the reviewer. It cannot
establish factual accuracy. Time-based expiry and strict version binding
can remove credit from still-useful work. An owner should inspect the
cited evidence and the separate counts in `schedule show`.

See [learning and recovery tests](../../src/schedules/team/tests/learning.rs)
and [feedback CLI tests](../../tests/e2e/schedules/learning.rs).
