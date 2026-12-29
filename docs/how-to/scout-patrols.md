# Run a recurring scout patrol

The [Rust release patrol](../examples/scouts/patrol.toml) checks the
official release announcements every 24 hours. Two scouts cover the
compiler and Cargo. A separate reviewer checks conflicting or aging
evidence and writes the report for each cycle. The plan allows up to
six attempts per cycle and 42 across the lifetime of the patrol.

For bounded changes to timing and research priorities, see
[Let a scout team plan its next cycle](scout-planning.md).
To investigate new subjects and use clues from another patrol, see
[Explore and share new findings](scout-exploration.md).

## Set up the paused example

1. Follow the [team setup guide](scout-teams.md#start-a-paused-trial) to
   configure a model and Web tools. Install the [Scout](../examples/scouts/scout/role.toml)
   and [Reviewer](../examples/scouts/reviewer/role.toml) roles.
2. Merge [patrol.toml](../examples/scouts/patrol.toml) into the Server's
   `server.toml`. Keep `enabled = false`. Include `scout` and `reviewer`
   in the existing `[collaboration]` table's `spawn` list. Preserve any
   other roles you need.
3. Start a developer thread with these grants and complete a turn. The
   parent needs `spawn_agent`, `search_web` and `read_url`. Use
   `nuo thread ls --json` to find its full durable ID. Replace
   `REPLACE_WITH_DURABLE_SESSION_ID` in the plan.
4. Run `nuo-server schedule show rust-release-patrol` under the same
   Server home. Verify the session, attempt budget and `paused` state.
   Review the optional spending thresholds below before enabling.
5. Set `enabled = true` when ready. The first cycle in this example is
   due immediately. Keep the Server running even if you close the client.

## Use installed roles without Web access

The [release patrol example](../../../nuo-lib/examples/monitoring/README.md)
uses two confined roles with no tools. It compares release notes supplied
in the plan. Activate both members and use their runtime IDs from
`nuo-server plugin list --json` in the schedule and `collaboration.spawn`.
Check the extension ID, revision and member before granting access.

To stop the whole patrol, pause it or remove a required role from
`collaboration.spawn`. Removing a grant affects other plans using that
role too. Once the Server reloads the change it cancels active work.
Restoring the grant lets the patrol continue within its original budget.

To deny future scheduled calls to one installed role, run
`nuo-server plugin revoke agent RUNTIME_ID`. This also works for a confined
role. Check for `revoked` in the inventory. A rejected report attempt
counts against the budget and can produce `report_failed`. Other roles
retain their grants. The command cannot recall data already sent.
After reviewing the package, `nuo-server plugin approve agent RUNTIME_ID`
clears the denial for a confined role without granting elevated access.

## Set the clock and attempt limits

Recurrence requires both `every_secs` in `[[schedules]]` and an explicit
`[schedules.team.patrol]` table. Set `tracking` and `max_runs` on the
schedule. Omit `on_event`, `on_change`, `cooldown_secs` and `goal`.
Apply the [team role and domain rules](scout-teams.md#divide-the-work).
The two domains in this example reuse the read-only `scout` role. The
schedule's `reviewer` role must differ from every scout role.

| Field | Meaning |
| --- | --- |
| `every_secs` | Base interval of 60–31,536,000 seconds. The example uses 86,400. |
| `at` | Optional first due time. Use a quoted whole-second timestamp with an offset. |
| `max_runs` | Lifetime attempt limit. It must cover at least one full `runs_per_cycle` allowance and can exceed 32. |
| `runs_per_cycle` | Per-cycle limit from the number of scouts plus one through 32. Reserve one attempt for the report. |
| `recheck_after_secs` | Age threshold of 1–31,536,000 seconds for independent review. The example uses 604,800 seconds, or seven days. |

The first due time anchors subsequent cycles. The Server skips missed
intervals and keeps cycles from overlapping. Restarting preserves spent
attempts. Failed, cancelled and interrupted work counts against the limits
and is never replayed automatically.

The example can fund seven cycles if each uses all six attempts. A cycle
can finish early and leave more attempts for later cycles. The patrol
ends when the remaining budget cannot cover every initial survey and the
report. With two scouts that minimum is three attempts. The seven-day
review threshold only matters if the patrol is still running then.

## Decide whether to use cost thresholds

The example leaves both monetary thresholds commented out. Initial
surveys can run concurrently within the host's limits. Enabling either
threshold makes this team's attempts run one at a time so the Server can
account for the previous attempt before starting another.

Use positive integer amounts in nano-USD. One unit is 10⁻⁹ USD. The
example values set `cycle_budget_nano_usd` to 200,000,000 (USD 0.20)
and `total_budget_nano_usd` to 1,000,000,000 (USD 1). You may set either
one alone. When both are present the cycle threshold cannot exceed the
total threshold.

**A request can exceed the threshold.** The Server estimates model cost
from provider-reported usage and current model prices. An attempt may
involve multiple requests. External tool and service charges are excluded.
If you enable a threshold, missing usage or pricing stops the patrol.
This includes an interruption that leaves an accounting gap. Check the
provider's usage records before starting another patrol.

With either threshold the Server runs one child at a time for this
patrol. It checks the remaining allowance before each model request.
A model switch applies to the next child. If a cycle reaches its own
threshold before every domain has had a turn, the Server withholds
that partial survey from shared knowledge and starts the next cycle
with the first domain it missed. The lifetime threshold ends the patrol.

For a fixed set of public pages, [check for source changes](scout-watch.md)
before spending model attempts on a new wave. This requires explicit
owner configuration.

## Understand repeat checks

Each cycle starts with independent surveys of all 2–8 domains. A domain
receives only its own historical evidence, marked as untrusted. The
Server keeps up to 64 finding keys with a current and, when available,
previous version for each. Earlier reports stay out of future prompts.
Use stable keys such as `rust-stable` and consistent wording for facts
that have stayed the same.

Disputes and rechecks take priority over ordinary follow-ups. The reviewer
checks findings that conflict with earlier evidence or reach the age
threshold. Repeating a finding in a survey leaves the review clock
unchanged. A successful independent review resets it. The Server keeps
up to 24 unresolved disputes alongside the accepted evidence. A later
single-source claim cannot settle a retained dispute. Late subscribers
receive only observations that are still current and eligible. A recorded
challenge withholds the old key even while other surveys are in flight.

When several initial surveys report the same fact from different URLs,
the patrol keeps its previous primary URL if it still has exact support.
If the URL disappears, the patrol selects a new primary source. A priority
change alone cannot republish an unchanged, still-supported citation.
See the [field trial](scout-field-trial.md) for source counts and limits.

For ordinary follow-ups the Server uses each domain's past contributions
to break ties after votes and current workload. After a full survey wave
the old scores halve. A domain earns four points for each new or changed
conclusion whose summary and URL it supplied. The score never removes a
domain's initial survey slot.

An unchanged fact does not trigger another `on_change` run. Each finished
cycle still produces one local completion alert with `notify = "high"`
or `"all"`. Set `notify = "off"` to silence alerts. Each receipt links to
its cycle's report and expires with it after ten retained cycles. Use
`nuo-server schedule ack rust-release-patrol N` with an alert's attempt
number in place of `N` to acknowledge through that alert.

## Inspect a patrol

```sh
nuo-server schedule list
nuo-server schedule show rust-release-patrol
nuo-server schedule inbox
```

Use `show` to inspect the patrol.

| Field | What to check |
| --- | --- |
| `team.sources`, `team.cycles[].sources` | Citation counts by key in the current cycle and totals for retained complete survey waves |
| `team.cycles_completed`, `team.cycles` | Total completed cycles and the ten latest cycle summaries |
| `team.remaining`, `team.cycle_remaining` | Unspent attempts over the lifetime and within the current or last cycle |
| `team.cycle_usage` | Requests, tokens and estimated spend for the current or last cycle |
| `team.usage` | Cumulative `requests`, `tokens` and estimated `cost_nano_usd`. Check `incomplete` before relying on the estimate. |
| `team.knowledge.rust-stable.current`, `team.knowledge.rust-stable.previous` | Current and prior evidence for the release key |
| `team.knowledge.rust-stable.expired`, `needs_review` | Whether a claim is too old or waiting for review |
| `team.disputes` | Unresolved conflicting claims and their most recent check times |
| `team.domain_scores` | Contribution scores used for follow-up assignments |
| `team.completion.report` | The reviewer's report when available |

Check `team.completion.reason` to understand the outcome.

| Reason | Interpretation |
| --- | --- |
| `completed` | The cycle produced a report. Verify the cited sources before acting. |
| `report_failed` | The final report attempt failed. Inspect the evidence receipt below. |
| `cost_unknown` | Spending could not be estimated reliably with a threshold enabled. The patrol stopped. |
| `cycle_cost_limit` | This cycle stopped at its cost threshold. Later cycles remain eligible within the lifetime limits. |
| `total_cost_limit` | The patrol reached its lifetime cost threshold and stopped. |

### Recover findings after a report failure

A failed synthesis leaves `report` and `report_attempt` null. In
`team.completion.fallback`, look for `source = "accepted_findings"`.
This is a Server-generated snapshot at `as_of`, also visible in the
matching inbox completion and the retained cycle. It carries no model
recommendation. Findings stay untrusted and can expire after settlement.

* `reviewed_keys` identifies displayed findings independently checked
  in that cycle. Other displayed findings came from accepted evidence.
* `accepted_count` covers all qualifying conclusions at settlement.
  `withheld_count` counts subjects the host could not include as accepted
  evidence. Check `truncated` for additional omissions due to the 12-item
  and 12 KiB finding limits.
* The snapshot can contain unchanged and normal-priority observations
  regardless of alert filtering. Existing `findings` in the inbox remain
  limited to the configured change notifications. A historical receipt
  with `source = "unavailable"` lacks a recoverable snapshot.

Set `enabled = false` to pause. You can edit `enabled`, `timeout_secs`
and `tracking.notify` in place. Use a new schedule ID for other changes,
including new cost thresholds or an increased attempt budget.
