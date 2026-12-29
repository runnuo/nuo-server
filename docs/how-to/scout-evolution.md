# Revise a patrol's milestones

A patrol investigating a Rust upgrade may find that one migration task
involves both a compiler flag and a Cargo setting. The reviewer can
propose splitting the task so the team can verify each change separately.
**Every milestone revision requires your approval**, even if the agenda
allows questions to start automatically.

## Enable revisions before the first run

Follow the [strategy setup](scout-strategy.md#define-milestones-before-the-first-run).
In [exploration.toml](../examples/scouts/exploration.toml), uncomment
the agenda, strategy and milestone blocks for `rust-release-discovery`.
Then uncomment these two lines in the first patrol. Leave both patrols
paused while you check the configuration.

```toml
[schedules.team.strategy.evolution]
max_changes = 8
```

An empty evolution table allows eight changes over the schedule's
lifetime. Set `max_changes` to 1–16. Each applied revision uses one
change, including a split that creates two milestones. Omit the table
to keep the initial milestones fixed. Adding the table after a run
requires a fresh schedule ID and budget. Pause the old plan and update
any `share_from` references to it.

Under the same Server home, inspect the initial strategy. Then set
`enabled = true` for the first patrol, keep the Server running and
repeat the commands after a cycle finishes.

```sh
nuo-server schedule strategy rust-release-discovery
nuo-server schedule show rust-release-discovery
```

## Check the proposed change and its evidence

The reviewer may include one `revision` in a cycle's report. The
`from` array names current milestones. The `to` array describes new
ones. This example splits `cargo-impact` into two narrower milestones.

```json
{
  "report": "The compiler flag and Cargo setting need separate compatibility checks.",
  "revision": {
    "action": "split",
    "from": ["cargo-impact"],
    "to": [
      {
        "id": "compiler-flag",
        "domain": "compiler",
        "objective": "Identify the replacement for the deprecated compiler flag.",
        "weight": 2
      },
      {
        "id": "cargo-profile",
        "domain": "cargo",
        "objective": "Identify the Cargo profile setting that enables the replacement.",
        "weight": 1
      }
    ],
    "keys": ["cargo-setting", "compiler-change"],
    "rationale": "Projects may set the flag directly or through a Cargo profile."
  }
}
```

| Action | Current IDs in `from` | New milestones in `to` |
| --- | --- | --- |
| `add` | `[]` | One |
| `split` | One | Two |
| `merge` | Two | One |
| `retire` | One | `[]` |

Check the two `keys` against the accepted findings and read the cited
pages. The findings must express different conclusions visible to the
reviewer. Two different domains must directly support them in the
cycle's initial surveys. Each new milestone needs a domain that
reported the same summary and URL as at least one of those findings.
That domain must belong to the initial scout roster and still be active.

The reviewer must explain the change in a nonblank `rationale` of up to
384 UTF-8 bytes. New milestones follow the
[strategy field rules](scout-strategy.md#define-milestones-before-the-first-run).
Each ID and objective must be new to this schedule. The Server compares
objectives after collapsing whitespace. Retired milestones still count
when checking for reuse. A patrol can have up to eight active milestones.
The same report's [agenda questions](scout-agenda.md) can target only
milestones that are already active.

## Record a decision

Read `strategy.milestones` for the active objectives. If `revision` is
null, there is no change to approve. When `open` is true, inspect
`revision.proposal` and `revision.status`. Replace `REF` with the full
64-character lowercase hexadecimal `revision.reference` from this
cycle. Check `revision.domains` for the two supporting domains.

| Status | What it means |
| --- | --- |
| `proposed` | The change passed the initial checks. You can decide while the window is open. |
| `dismissed` | The proposal lacked eligible evidence or fell outside the strategy rules. It has no voting reference. |
| `blocked` | A current check prevents approval or stopped the change from taking effect. |
| `applied` | The Server recorded the approved change. |
| `rejected` | The owner declined the change. |
| `expired` | The next cycle began without a decision, or the patrol had too few attempts left to open another cycle. |

For a dismissed or blocked revision, check `revision.blocked_by`.

| Value | What to check |
| --- | --- |
| `scope` | Check the active IDs, prior objectives, original domains and change allowance. |
| `evidence` | Inspect the finding versions, their age and support in the latest surveys. |
| `feedback` | Check whether either finding was marked disputed or irrelevant. |
| `domain` | Check whether a roster decision removes a proposed domain. |
| `budget` | Check the remaining probes and attempts across the next two cycles. |

The preview accounts for pending [feedback](scout-learning.md) and
[roster changes](scout-governance.md) at the earliest next attempt.
Disputed, irrelevant, changed or stale findings can block a revision.
Adding, splitting and merging also require room for an investigation
under the strategy and patrol limits. A new target needs at least one
survey cycle to propose a question and a second cycle to investigate
and verify it. This check reserves no attempts. Other work or spending
limits may still prevent the investigation.

Choose one command for the current proposal.

| Command | Effect |
| --- | --- |
| `nuo-server schedule strategy rust-release-discovery REF approve` | Approve the complete revision. |
| `nuo-server schedule strategy rust-release-discovery REF reject` | Decline the proposal. |
| `nuo-server schedule strategy rust-release-discovery REF clear` | Withdraw a pending decision. |

Check `revision.pending` and `revision.will_apply` in the response.
`revision.supersedes` lists the open question IDs affected by the edit.
Run `schedule agenda` to preview which questions could start under the
pending decisions. Clear the revision to restore the earlier preview
while the decision window is open. The active milestones stay
unchanged while a decision is pending. When the Server records the
**first attempt of the next cycle**, it checks eligibility again and
applies the approved revision if it still qualifies.

These commands spend no model attempts. Pending decisions survive a
restart. To allow more review time, pause the patrol before that first
attempt. Leave its configuration in place. Run `schedule strategy` again
before resuming.

## Verify what changed

After the next cycle starts, run `schedule strategy` again. Compare
`strategy.milestones` with the original proposal.

| Field | What to check |
| --- | --- |
| `strategy.evolution.max_changes`, `strategy.evolution.remaining` | Lifetime change allowance and unused changes. |
| `strategy.evolution.domains`, `strategy.evolution.used_ids` | Eligible initial domains and IDs already assigned. |
| `strategy.evolution.coverage` | Current, stale and disputed evidence and source counts for each eligible domain, including domains without milestones. |
| `strategy.evolution.history` | A summary of applied edits by cycle, with the action, old and new IDs and a brief evaluation. |
| `history` | Each applied change's original `cycle`, `attempt`, `proposal`, `reference` and supporting `domains`, plus the `applied` timestamp. |

Use [revision evaluations](scout-evaluation.md) to compare the answers
and investigation costs for each change. Check `history[].evaluation`
for one revision and `strategy.evolution.summary` for all of them.
Compare with `strategy.evolution.initial` for the original milestones.

Run `nuo-server schedule agenda rust-release-discovery` to check affected
questions. Open questions for removed milestones become `superseded`.
Replacement milestones inherit neither completed answers nor approvals.
They need their own eligible questions and independent verification.
Editing milestones leaves the overall goal, roster and tool grants intact.

The strategy keeps its cumulative probe count. A split, merge or
retirement cannot refund probes or increase the schedule's attempt or
spending limits. If you retire the last milestone, `strategy.action`
becomes `hold`. Regular surveys, checks and reports can continue within
those limits.

See [ADR-0029](../adr/0029-scout-evolution.md) for the approval and recovery rules.
