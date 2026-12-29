# Review and change a scout team's roster

Use [governance.toml](../examples/scouts/governance.toml) to let a
[planning patrol](scout-planning.md) change its research assignments
between cycles. In this example the compiler and Cargo scouts check a
Rust release. If their findings suggest extra work for crate maintainers,
the reviewer can propose adding `ecosystem`. You decide whether that
domain gets a survey slot. The example starts paused with automatic
approval disabled.

## Set the scope before the first run

Follow the [patrol setup](scout-patrols.md#set-up-the-paused-example)
using `governance.toml` and the ID `rust-release-governance`. Keep the
`scout` and `reviewer` grants, configure the model and Web tools, and
replace the session placeholder with a durable parent thread ID. Keep
the example's `[schedules.team.patrol.planning]` table. Governance
requires planning.

The example declares one candidate under the same schedule.

```toml
[schedules.team.governance]
auto_add = []

[[schedules.team.governance.candidates]]
domain = "ecosystem"
role = "scout"
```

* Omit the governance table to keep roster suggestions advisory. An
  empty table enables manual merges and retirements. Both lists default
  to empty.
* Declare up to eight candidates. Use distinct [domain labels](scout-teams.md#divide-the-work)
  outside the initial roster. Each candidate must reuse an initial scout
  role. A label grants no tools, Web access or additional permissions.
* To allow automatic additions, set `auto_add = ["ecosystem"]` before
  starting this plan. Every entry must name a distinct candidate.

Run `nuo-server schedule show rust-release-governance` under the same
Server home. Check the session, `paused` state, `team.policy` and
budget. Set `enabled = true` when ready. The first cycle is due
immediately. Keep the Server running.

## Inspect a proposal

After a cycle finishes, inspect the report, the evidence behind its
recommendations and the proposed next roster.

```sh
nuo-server schedule show rust-release-governance
nuo-server schedule review rust-release-governance
```

`show` includes `team.completion.report`, `team.board` and
`team.planning.proposals`. Check the cited URLs yourself. A reviewer
can submit up to three recommendations, including a research `focus`.
The Server handles focus within existing assignments. Only these
roster actions appear in `review`.

| Action | Evidence and effect |
| --- | --- |
| `add` | Cite an accepted finding visible to the reviewer. Only a configured candidate can join. |
| `merge` | Both active domains supplied the accepted summary and URL for the cited key. The source domain leaves and the target in `into` can consult its retained evidence. |
| `retire` | The domain had two consecutive successful empty surveys and supported no accepted finding this cycle. It gives up its survey slot. |

The review window opens after a cycle settles if another cycle is
scheduled. It closes when the Server records the first attempt of that
next cycle. Check `next_due` in `show` while the plan is waiting.
For more time, set `enabled = false` during the window. You can still
review and vote while paused. Keep the schedule in `server.toml` and
re-enable it when ready.

`review` needs an existing ledger. Its `active` list shows the current
roster. Compare it with `next_roster` to see the effect of your choices.
Outside a review window, `next_roster` is `null` and `proposals` is empty.
During a window an empty proposal list can also mean the reviewer had
no eligible roster suggestions.

## Record a decision

Find the intended entry in `proposals`. Read its `proposal` and
`status`, then replace `REF` in one command below with the entry's full
`id`. Each reference has 64 lowercase hexadecimal characters and
identifies a specific recommendation for that cycle.

| Command | When to use it |
| --- | --- |
| `nuo-server schedule approve rust-release-governance REF` | Accept a `pending` proposal or explicitly confirm an `auto_approved` addition. |
| `nuo-server schedule reject rust-release-governance REF` | Veto a `pending`, `auto_approved` or `blocked` proposal. |
| `nuo-server schedule revoke rust-release-governance REF` | Withdraw an `approved` or `auto_approved` change before it takes effect, or request the undo described below. |

These local commands return an updated review and spend no attempts.
Decisions survive restart. An unknown or stale reference fails. A
`rejected` or `revoked` proposal cannot be approved again under that
reference. A `blocked` proposal exceeds a roster, candidate or budget
limit. Check `next_roster` after each decision.

Only one roster change can take effect per cycle. An explicit approval
takes precedence over automatic selection. To switch your approval,
revoke the first choice before approving another. At the first recorded
attempt of the new cycle, `approved` becomes `applied`, `auto_approved`
becomes `auto_applied`, and remaining `pending` proposals become
`expired`. A vote cannot change a cycle already in progress.

## Control automatic additions

Only `add` can receive automatic approval. The Server selects the first
eligible addition in report order. In addition to the roster and budget
checks, all of the following must hold.

* The candidate appears in `auto_add` and has no owner veto.
* The cycle completed without a failed survey, follow-up, independent
  review or report, without a cost stop and without dismissed survey leads.
* At least two different domains independently supplied the accepted
  key, normalized summary and exact source URL in this cycle's initial
  surveys. Earlier cycles, follow-ups and the reviewer's own check
  cannot supply a missing vote.
* The conclusion was visible in the report evidence. Its verification
  age must stay below `recheck_after_secs`, seven days in the example.
  The preview checks freshness at the later of the next due time and
  now. The Server checks again when work starts. If the evidence ages
  out during a pause, automatic approval lapses.

Inspect `team.planning.auto_support` and `team.planning.verified` when
present. Two domains may cite the same inaccurate source. A board status
of `corroborated` also allows different URLs, which cannot qualify a
proposal for automatic approval. An explicit approval can still
authorize a grounded suggestion that lacks fresh, matching evidence.
Check the sources before doing so.

Rejecting or revoking an addition blocks future automatic additions of
that domain when the decision takes effect. Merging or retiring a domain
also blocks automatic readmission. Check `auto_blocked` in `review`.
Explicitly approving a later eligible addition clears its block when
applied. Readmitting a merged candidate also stops forwarding its
history to the merge target. A veto can leave another candidate
eligible, so inspect the updated preview.

## Undo the last change

During a later review window, use the full `reversible.id` from
`review` as `REF` with `schedule revoke`. Check `reverting` and
`next_roster`. The previous roster must fit the remaining attempt budget.
Undo uses the single change slot and takes effect with the next cycle.
Undoing an addition also blocks automatic readmission.

There is one level of undo. Applying another roster change replaces the
previous undo record. Undo restores assignments and merge mappings.
Reports, findings, spent attempts and charges remain in the ledger.
Only declared candidates can join through `add`, so consider the undo
window before removing an initial domain.

## Check the budget and history

Keep 2–8 active domains. Both `runs_per_cycle` and the remaining lifetime
attempts must cover every active survey plus one report. With six slots,
adding `ecosystem` leaves two slots for follow-ups or independent checks.
The initial two domains cannot merge or retire until the roster grows.
All cycles share the example's 42 attempts and any configured
[spending thresholds](scout-patrols.md#decide-whether-to-use-cost-thresholds).
Once the patrol has no successor, the review window stays closed.

Use `show` to audit the result.

| Field | What to check |
| --- | --- |
| `team.governance.active`, `merged`, `revision` | Committed assignments, evidence inheritance and roster revision |
| `team.cycles[].governance` | Recorded votes, proposal outcomes and any reversal once the next cycle starts |
| `team.governance.lifetime_quality` | Cumulative survey counters, including domains that left the roster |
| `team.planning.quality` | Rolling counters for up to ten closed cycles |
| `team.remaining`, `team.usage` | Unspent lifetime attempts and cumulative model usage |

The Server retains the latest ten cycle summaries, up to 64 finding
keys and up to 24 unresolved disputes. Evidence keeps its original
attribution through a merge. The receiving domain can see a bounded
selection of that history as untrusted data. Old reports and proposal
rationales stay out of later instructions.

You can edit `enabled`, `timeout_secs` and `tracking.notify` in place.
Use a new ID for policy changes, including a new candidate list or
`auto_add` rule. A new ID starts fresh history and spending allowances.
Pause the earlier plan first to avoid duplicate work.
