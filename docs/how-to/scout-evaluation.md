# Evaluate a patrol's milestone changes

After splitting a migration task into two milestones, check whether the
team found answers that still hold and how many probes it spent. Every
patrol with [milestone revisions](scout-evolution.md) enabled includes
this evaluation automatically.

## Find an applied change

Run the following command under the patrol's Server home.

```sh
nuo-server schedule strategy rust-release-discovery
```

Find the entry in the top-level `history` array by its `cycle` and
`proposal`. Only applied changes appear here. Look under `revision`
for a pending decision.

| Field | What it covers |
| --- | --- |
| `history[].evaluation` | Results for the milestones that one change introduced. |
| `history[].targets` | One row per new milestone ID, with its standing and probe counts. |
| `history[].removed` | Earlier milestones removed by the change, for context. Their results stay with their original IDs. |
| `strategy.evolution.summary` | Results across all milestones introduced by applied revisions. |
| `strategy.evolution.initial` | Results for the milestones in the original configuration. |

The Server attributes work by milestone ID. A split creates two targets,
an addition or merge creates one, and a retirement creates none. The
two lifetime totals each include milestones later removed. If you merge
two milestones, the merged milestone starts with its own results.
For just the active set, inspect `strategy.milestones`.

## Read the completion rate

For the [example split](scout-evolution.md#check-the-proposed-change-and-its-evidence),
suppose the team verifies a compiler flag but finds no answer for the
Cargo profile. The evaluation has `targets = 2`, `satisfied = 1` and
`completion_rate = 0.5`. If the compiler evidence expires, the rate falls
to zero. The earlier verification still counts under `verified`.

| Field | How to interpret it |
| --- | --- |
| `targets` | Number of milestones in this evaluation. |
| `satisfied` | Targets with a qualifying verified answer. |
| `useful` | Satisfied targets whose answers received a `useful` [owner rating](scout-learning.md). |
| `completion_rate` | `satisfied / targets` on a 0–1 scale. The rate is null if there are no targets or any target has unknown standing. |
| `verified` | Historical count of probes that produced a confirmed answer. A target can have several verifications. |
| `lost_credit` | Targets that had a verified answer and no longer qualify. |
| `untried` | Targets with no settled probe. A first probe may still be in progress. |
| `unanswered` | Targets with at least one settled probe but no verified answer. |
| `unknown` | Previously verified targets whose standing at removal was never recorded. |

Inspect each target's `id`, `standing`, `probes` and `verified`. Use
`first_verified_cycle` to see when a probe first succeeded. An active
target's standing can change as evidence ages or the owner rates a
finding. When a later change removes it, `retired_after` identifies
the last cycle before removal. The Server freezes its standing then.

| Standing | What to check |
| --- | --- |
| `verified`, `useful` | The answer qualifies. Check its source before acting. |
| `no_answer` | The target has no settled probe yet. |
| `unconfirmed` | The target has settled probes but none produced a verified answer. |
| `disputed`, `irrelevant` | Review the finding and any owner feedback. |
| `replaced`, `stale`, `needs_review`, `evicted` | The original verified evidence changed, expired, requires review or left the patrol's knowledge. |
| `unknown` | An older record lacks the removal snapshot for a previously verified target. |

If the review window is open, `schedule strategy` previews pending
feedback and evidence expiry at the earliest next attempt. Compare
with `team.strategy` in `schedule show` for current progress.

## Check investigation costs

Read `probes` for settled investigations and `pending` for work still
in progress. The strategy charges a probe when it starts. The
evaluation records its results when the cycle closes. To reconcile
`strategy.spent`, add `probes` and `pending` from both
`strategy.evolution.initial` and `strategy.evolution.summary`.

For an unsuccessful probe, check `empty`, `duplicate`, `failed` and
`unconfirmed`. These count individual probe outcomes. A probe followed
by an independent review uses two `attempts`. An empty probe that skips
review uses one. Surveys and reports have separate costs.

Check `usage.requests`, `usage.tokens` and `usage.cost_nano_usd` for
those attempts. One attempt can involve several model requests. Divide
the estimated cost by 1,000,000,000 to get US dollars. If
`usage.incomplete` is true, the available totals cover only known usage.
If any older probe lacks details, `missing_detail` counts those probes,
`attempts` is null and `usage.incomplete` is true. Treat missing cost
as unknown. For the patrol's [total usage](scout-patrols.md), inspect
`team.usage` with `nuo-server schedule show rust-release-discovery`.

The reviewer receives a short summary of earlier outcomes when
considering future changes. The evaluation leaves permissions,
priorities, budget limits and owner approvals unchanged. A high
completion rate reflects agreement with a reviewer. Check the original
sources and whether the answers helped your project before approving
another change.

## Mark a decision helpful or mistaken

Use the full `history[].reference` of an **applied** change. Choose one
command. Each command returns the updated strategy view.

| Command | Effect |
| --- | --- |
| `nuo-server schedule strategy rust-release-discovery REF helpful` | Mark this change helpful. |
| `nuo-server schedule strategy rust-release-discovery REF mistake` | Record that you would reconsider this decision. |
| `nuo-server schedule strategy rust-release-discovery REF unrate` | Remove your assessment. |

Check `history[].verdict`. A null value means unrated. Your latest
assessment replaces the earlier one. It does not undo the change, alter
a pending approval or charge a model attempt. Use
[revision approval](scout-evolution.md#record-a-decision) for an open
proposal and [finding feedback](scout-learning.md) for an individual
answer. A useful finding can still come from a costly detour.

`strategy.evolution.verdicts` counts `helpful`, `mistake` and `unrated`
changes. The `mistake_rate` is the fraction of **rated** decisions marked
as mistakes. With one mistake, three helpful decisions and two unrated
changes, the rate is 0.25. With no assessments the rate is null.

You can rate applied changes while the configured patrol is paused or
finished. `schedule strategy` reflects your changes immediately. The
worker records the latest assessments when it claims the next cycle's
first survey. `schedule show` reflects that recorded snapshot. Assessments
made later can inform a future cycle. Earlier reviews stay intact.

See [ADR-0030](../adr/0030-scout-evaluation.md) for the accounting and
recovery rules.
