# Set a patrol's research strategy

Suppose you have four investigations to spend on a Rust upgrade. You
want the team to prioritize compiler compatibility while still checking
for changes to Cargo settings. A strategy lets you specify both outcomes
and share a limit across all the questions the team proposes.

## Define milestones before the first run

Start with the [paused agenda setup](scout-agenda.md#set-up-a-paused-trial).
In [exploration.toml](../examples/scouts/exploration.toml), uncomment
the agenda and the strategy blocks for `rust-release-discovery`. Leave
the second patrol paused. The first patrol's `prompt` defines the overall
goal. Give each milestone an objective that one new fact could satisfy.

```toml
[schedules.team.strategy]
max_probes = 4

[[schedules.team.strategy.milestones]]
id = "compiler-impact"
domain = "compiler"
objective = "Identify a source change needed to compile an existing project."
weight = 2

[[schedules.team.strategy.milestones]]
id = "cargo-impact"
domain = "cargo"
objective = "Identify a Cargo setting that must change when upgrading."
```

The strategy requires an agenda and 1–8 initial milestones. Omit the
strategy table to keep the ordinary agenda. To review proposed changes
to milestones during a patrol, enable [milestone revisions](scout-evolution.md)
before the first run. Otherwise, leave the evolution block commented.

To change the configured strategy after a run, pause the patrol and use
a fresh schedule ID and budget. Update any patrol that refers to the old
ID through `share_from`.

| Field | Rules |
| --- | --- |
| `strategy.max_probes` | Required. Choose 1–64, up to the schedule's `max_runs`. |
| `id` | Unique within this strategy. Use 1–48 ASCII letters, digits, underscores or hyphens. |
| `domain` | Name an initial scout domain exactly. Several milestones can use the same domain. |
| `objective` | Use 1–384 UTF-8 bytes with no surrounding whitespace, control characters or bidirectional formatting marks. |
| `weight` | Choose 1–8. The default is 1. Higher weights give a milestone more opportunities when several qualify. |

## Review proposed questions

Under the same Server home, inspect the paused plan before its first
run. Check the assigned domains, objectives, weights and unused budget.
The agenda shows an empty list and a closed decision window.

```sh
nuo-server schedule show rust-release-discovery
nuo-server schedule agenda rust-release-discovery
```

Enable the first patrol and run these commands again after its first
cycle. Each question in the reviewer's report must include the exact
`milestone` ID. For example, the reviewer could propose this question
if both findings appear in the evidence supplied for the report.

```json
{
  "question": "What source edit lets a project compile under the new Cargo setting?",
  "keys": ["compiler-change", "cargo-setting"],
  "milestone": "compiler-impact"
}
```

The usual [agenda evidence rules](scout-agenda.md#review-the-evidence)
apply. In this example, the compiler scout must directly support at
least one of the two accepted findings in its initial survey. Its
summary and source URL must match the accepted finding. The assigned
domain leads the first probe, then retries alternate between the two
supporting domains. Questions about the same two statements merge
within a milestone. Different milestones may use the same pair.

The example uses manual approval. Use the question's current
`reference` in place of `REF`.

```sh
nuo-server schedule agenda rust-release-discovery REF approve
```

The [decision window](scout-agenda.md#decide-before-the-next-cycle)
and the stricter conditions for automatic starts still apply. A
milestone cannot authorize a question, change roles or grant tools.

## Track spending and progress

Inspect `team.strategy` in `schedule show` or `strategy` in
`schedule agenda`. Match a question's `milestone` to `milestones[].id`.

| Field | What to check |
| --- | --- |
| `max_probes`, `spent`, `remaining` | The lifetime allowance, charges including a probe in progress and available probes. |
| `limit` | A binding limit, or null. Check for `probe_limit`, `attempt_limit`, `cost_unknown` or `total_cost_limit`. |
| `milestones[].coverage` | Counts for the whole assigned domain. The `gaps` list flags no current evidence, limited citation hosts, stale claims and disputes. |
| `satisfied` | Number of milestones with a current, independently confirmed answer. |
| `focus` | The milestone being investigated or the next eligible choice. New evidence, approvals and available attempts can change this choice. |
| `milestones[].probes`, `status` | Spending and current progress for each milestone. |
| `milestones[].gap`, `last_answer` | Why the milestone needs work and the key of its latest verified answer, if any. A past answer can become stale. |
| `milestones[].accept_proposals` | Whether this milestone can receive new questions. It needs a gap, an active domain and remaining probes. |

Use `action` to decide what to inspect next. For `review`, check the
proposals awaiting a decision. For `seek_evidence`, the team needs
supporting observations. For `hold`, check the current roster and
blocked questions. `continue` and `pivot` identify a direction under
`focus`. A pivot follows a probe that produced no verified answer.
`complete` means every milestone is currently satisfied. `stop` means
a limit prevents further investigations with work still outstanding.
A positive `remaining` counts unused probes only. The patrol also needs
enough ordinary attempts for the surveys, investigation, verification
and report. A governed roster may shrink before the next cycle.

`schedule show` displays current evidence. During an open approval
window, `schedule agenda` projects feedback, roster changes, approved
revisions and evidence expiry at the earliest next claim. Use
`schedule strategy` on a patrol with [revisions](scout-evolution.md)
enabled to see which milestones are active, which changes are pending
and [how earlier revisions performed](scout-evaluation.md). Inspect
`team.cycles[].agenda.strategy` for the assessment at each retained
cycle close.

### How the limits interact

* `agenda.max_probes = 2` allows up to two probes per question, also
  bounded by `exploration.idle_cycles`.
* `strategy.max_probes = 4` allows four probes in total across all
  questions and milestones for this schedule's lifetime.

Each claimed probe spends one unit, even if it fails, returns nothing,
is interrupted or fails independent review. There are no refunds. The
probe and any independent check also use the patrol's ordinary attempts.
Once the shared limit runs out, ordinary surveys, checks and reports can
continue within the remaining patrol budget.

The patrol can probe at most one question per cycle. If the previous
probe was unsuccessful, its milestone yields to another eligible
milestone when possible. Among the remaining choices, the Server picks
the smallest `(probes spent on this milestone + 1) / weight`. Ties favor
the milestone with fewer probes, then the normal agenda order. With
both milestones eligible at the outset, the compiler score is 1/2 and
the Cargo score is 1. The compiler question goes first.

### When an answer counts

The independent reviewer must confirm that the new finding answers
the question, satisfies the full milestone and advances the patrol's
goal. The Server credits the answer when the cycle closes. Other open
questions for that milestone become `superseded`.

Completion depends on the exact version of the verified finding. If it
expires, changes or is challenged, check `gap`. The team can propose a
new question if the domain remains active and probes remain. Prior
spending still counts even after the original question leaves the
ten-cycle agenda history. Inspect the cited pages before acting because
agreement between models cannot establish accuracy.
