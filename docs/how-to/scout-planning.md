# Let a scout team plan its next cycle

Use [planning.toml](../examples/scouts/planning.toml) when a team needs
to follow emerging subjects, revisit gaps and slow down during quiet
periods. The Server chooses a delay and at most one research priority per
existing domain. The reviewer can suggest roster changes for the owner.
No suggestion grants access, adds an attempt or installs a role.

## Start with an explicit policy

Follow the [patrol setup](scout-patrols.md#set-up-the-paused-example)
using `planning.toml` and schedule ID `rust-release-planning`. Keep the
example paused while configuring the parent thread, model, roles, tools
and budget. To adapt a running patrol, use a new ID and pause the old
plan first if duplicate work would be costly. A new ID starts a fresh
ledger and spending allowance.

The example keeps `every_secs = 86400` on the schedule and adds this
table under the patrol.

```toml
[schedules.team.patrol.planning]
min_interval_secs = 3600
max_interval_secs = 259200
```

Choose intervals satisfying
`60 <= min_interval_secs <= every_secs <= max_interval_secs <= 31536000`.
Set both bounds equal to the base interval to enable prioritization with
a constant wait after completion. Omit the table to retain the original
[fixed clock](scout-patrols.md#set-the-clock-and-attempt-limits).

To use spare attempts for a new question, enable
[exploration](scout-exploration.md). A second patrol in the same
parent session can use a verified discovery as a clue for its own search.
Use a [research agenda](scout-agenda.md) to review proposed questions
and set a limit on attempts per question.

To rate findings and use past review results to prioritize optional work,
enable [patrol learning](scout-learning.md) before the first run. It works
with or without exploration.

## Interpret the next due time

The first cycle starts at the configured `at` time or as soon as the
plan is enabled. Subsequent delays start at cycle completion. A late
wake runs one cycle and computes a new deadline when it finishes. The
first matching rule wins.

| `team.planning.reason` | Condition | Example wait |
| --- | --- | --- |
| `degraded` | Survey, follow-up, review or report failed, or a cost threshold stopped the cycle | 3 days |
| `high_priority_change` | An accepted new or changed observation has high priority | 1 hour |
| `new_review` | A subject needs review and was absent from the preceding cycle's unresolved set | 1 hour |
| `quiet` | No changes, unresolved subjects or deferred leads remain | 3 days |
| `baseline` | Other work, including persistent unresolved subjects | 1 day |

A successful but inconclusive review leaves the question open. A failed
request triggers backoff. A priority-only edit cannot trigger a change.
Use `next_due` to determine whether a successor will actually run.
Lifetime exhaustion and unknown spending under a monetary threshold
stop further dispatch. The [patrol spending rules](scout-patrols.md#decide-whether-to-use-cost-thresholds)
continue to apply.

## Review the evidence and recommendations

```sh
nuo-server schedule show rust-release-planning
nuo-server schedule inbox
```

After the first cycle, inspect `team.planning` in the detailed response.
While a cycle is running this shows the last completed decision.
The latest ten summaries in `team.cycles` include each cycle's own
decision and counters.

| Field | Meaning |
| --- | --- |
| `emerging`, `high_priority_changes` | Previously unseen keys in retained knowledge and important changes |
| `unresolved`, `reviewed`, `failed_checks` | Subjects still open, independent checks attempted and unsuccessful follow-up or review requests |
| `single_domain`, `deferred_leads` | Conclusions supported by one domain without independent review, and leads that lacked a slot |
| `focus` | One selected key and reason per eligible domain |
| `quality`, `window_cycles` | Per-domain totals over up to ten completed cycles |
| `proposals`, `dismissed` | Recommendations with supporting evidence and the number that lacked support |
| `reason`, `interval_secs` | Host decision and corresponding delay |

The reviewer can return a report alone or add up to three proposals.
The following example assumes the compiler scout supplied the accepted
`rust-stable` finding.

```json
{
  "report": "Review compatibility with the new compiler release.",
  "proposals": [
    {"action":"focus","domain":"compiler","key":"rust-stable","rationale":"Check target compatibility."},
    {"action":"add","domain":"ecosystem","key":"rust-stable","rationale":"Inspect downstream toolchain support."}
  ]
}
```

* `focus` is eligible only for a domain that supplied the accepted summary
  and source URL. The next survey rechecks the subject within its normal
  assignment. Expired or challenged evidence goes to independent review.
* `add` must cite a visible accepted key and suggest a new label.
* `merge` names the existing `domain`, another existing domain in `into`
  and a key whose accepted summary and URL both domains supplied.
* `retire` requires two consecutive successful empty surveys and no
  accepted finding supported by that domain in the latest cycle.

In this example, changing the roster requires a new plan. To review
and apply changes within the same investigation, configure
[roster governance](scout-governance.md) before its first run.

Malformed proposals invalidate the report. A well-formed recommendation
without sufficient evidence is discarded while the report is retained.
An omitted conclusion cannot justify a reviewer proposal. No report or
rationale becomes a later instruction.

## Understand the feedback window

For each domain, `surveys`, `failed` and `empty` describe coverage.
`accepted` counts matching survey findings, `confirmed` counts those
also supported by independent review, and `contradicted` counts summaries
that disagreed with a resolved review. These counters describe observed
agreement and coverage. They cannot establish factual accuracy or source
independence.

A domain keeps its initial survey slot. For equally nominated
follow-up targets with equal current workload, the Server favors fewer
failed surveys and contradicted claims, then uses the contribution score.
Earlier problems age out after ten cycles. Deferred independent checks
gain precedence. Among equal focus candidates the least recently selected
key goes first. The same objective and granted roles remain in force.
