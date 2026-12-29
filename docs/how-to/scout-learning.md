# Give a patrol feedback

Use feedback to tell a patrol which findings matter or to request a
fresh check of a claim. With learning enabled, the Server also uses
past reviews to rank optional follow-ups and exploration topics. These
decisions stay local to the patrol. They require no model training.

## Enable learning before the first run

Follow the [paused example](scout-exploration.md#start-the-two-paused-patrols).
In [exploration.toml](../examples/scouts/exploration.toml), uncomment
`learning = true` in the first patrol's existing planning table.

```toml
[schedules.team.patrol.planning]
min_interval_secs = 21600
max_interval_secs = 172800
learning = true
```

This enables learning for `rust-release-discovery` alone. You can leave
the second patrol paused. Any [planned patrol](scout-planning.md) can
use learning, even without exploration or roster governance. The default
is `false`. Changing this setting after a run changes the plan's identity.
Pause the old plan and use a new schedule ID with a fresh budget. Update
any `share_from` references and use new IDs for affected existing plans.

## Rate a finding

After the first cycle, run these local commands under the same Server home.

```sh
nuo-server schedule show rust-release-discovery
nuo-server schedule feedback rust-release-discovery
```

Check `next_due` in `show`. The feedback window opens when a cycle ends
with another cycle scheduled. It closes when the Server records the next
cycle's first attempt. A closed window has no usable references.
To allow more time, set `enabled = false` while the window is open. Feedback remains available while paused and survives
a restart. Re-enable the plan when ready.

When `open` is true, locate the claim in `findings` by its `key`, `summary`
and `url`. Review the source yourself. Replace `REF` in **one** command
below with the full 64-character lowercase hexadecimal `reference` from
that entry. A reference belongs to that plan, cycle and finding version.
If the Server rejects a stale reference, list the findings again.

| Command | Effect |
| --- | --- |
| `nuo-server schedule feedback rust-release-discovery REF useful` | Favor this finding when selecting a survey focus and ranking optional work. |
| `nuo-server schedule feedback rust-release-discovery REF irrelevant` | Lower its priority and skip it as a survey focus. The evidence remains available. |
| `nuo-server schedule feedback rust-release-discovery REF disputed` | Withhold the claim and request independent review once the rating takes effect. |
| `nuo-server schedule feedback rust-release-discovery REF clear` | Cancel a pending label on an unrated finding or schedule removal of an applied rating. |

`rating` shows the applied label. `pending` shows the change queued for
the next cycle. To keep an existing rating after queuing a different one,
submit the existing rating again. A replacement summary or URL loses the
old rating.

## Know when a challenge takes effect

**Pending feedback does not stop sharing.** The Server applies feedback
when it records the first attempt of the next cycle. If you need to
suspend sharing sooner, pause the publishing patrol. Feedback cannot
recall evidence already delivered or rewrite past reports, alerts or
acknowledgements.

Once a dispute takes effect, the Server marks the old evidence expired,
withholds it from `on_change` subscribers and shared exploration, and
queues an independent check. A fresh survey alone cannot settle it.
Leave at least one attempt beyond the initial surveys and report so the
reviewer can run. A correction or reaffirmation clears the dispute.
An inconclusive check leaves the claim pending review. Clearing a rating
cannot resolve a separate evidence conflict.

The Server checks a queued `on_change` batch again before the child starts.
If any finding in the selected batch is no longer eligible, the Server
cancels the whole attempt. That attempt still counts against the limit.
The subscriber waits for a new change instead of replaying the old event.

If you also use [roster governance](scout-governance.md), run
`nuo-server schedule review rust-release-discovery` after rating a finding.
The preview accounts for pending feedback. An `irrelevant` or `disputed`
finding cannot support an automatic addition. Explicit owner approval
remains a separate decision subject to roster, permission and budget
limits. A `useful` rating grants no permissions.

## Inspect the results

Use `schedule show` to compare `team.knowledge` and `latest_change` with
the report. Under `team.learning`, inspect these fields.

| Field | Meaning |
| --- | --- |
| `ratings` | Applied labels by finding key. |
| `sources.hosts` | Review results by normalized host, including confirmations, contradictions, reaffirmations and corrections. |
| `directions` | Exploration attempts, verified results, retained findings and their usefulness by topic digest. Match the digest to `team.exploration.topics[].topic`. |

The Server keeps source and exploration statistics for up to 32 cycles
and tracks at most 64 source hosts. The ordinary cycle history still
covers ten cycles. Applied preferences follow the retained finding
version independently of those windows. Repeated citations cannot
multiply a host's vote within a cycle. Mixed results
cancel and a correction to an older claim carries no penalty. Scores
measure agreement with reviewers. They cannot establish factual accuracy
or source independence.

Check the `adjustment` shown on a nominated board entry or exploration
topic. An owner's direct preference contributes +3 for `useful` and −3
for `irrelevant`. Without a preference, host and direction scores together
can move a local topic by at most two points. A host needs a net two
positive or negative cycles for one point and five for two points.

A direction keeps credit only while its original review is current
and its finding is still retained. A later verification of the same
text does not restore that original credit. The
[scoring decision](../adr/0026-scout-learning.md) gives the formula.

Feedback commands spend no attempts. A later review uses the existing
attempt and model budgets and can call external tools. Treat the local
ledger, finding text, URLs and reports as private. Feedback does not
expand tool access or restrict which sites the Web tools can contact.
