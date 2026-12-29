# Manage a patrol's research agenda

Suppose the compiler scout reports a language change and the Cargo scout
reports a new build setting. The reviewer can propose a question about
how the two interact. You can approve it for investigation on a later
cycle, reject it or stop an investigation already on the agenda.

**Enabling the agenda limits exploration to active questions.** The
first cycle runs its regular surveys, checks and report. If no question
is eligible, the patrol leaves its spare exploration attempts unused.

## Set up a paused trial

Follow the [exploration setup](scout-exploration.md#start-the-two-paused-patrols).
In [exploration.toml](../examples/scouts/exploration.toml), uncomment
the entire agenda block for `rust-release-discovery` before enabling
that plan. You can leave the second patrol paused.

```toml
[schedules.team.agenda]
auto_start = false
max_probes = 2
lifetime_cycles = 6
```

An empty table uses these defaults. Omitting the table keeps the agenda
off. A patrol needs both [planning](scout-planning.md) and
[exploration](scout-exploration.md). [Learning](scout-learning.md) is
optional. Changing the policy of an existing patrol requires a fresh
schedule ID and budget. Pause the old plan first.

To set goals for the whole agenda and limit the total number of probes,
add a [research strategy](scout-strategy.md) before the first run.
With a strategy, each question in the report must also name a milestone.

| Setting | Effect |
| --- | --- |
| `auto_start` | Keep `false` for manual approval. Set `true` to allow automatic starts under the additional evidence rules below. |
| `max_probes` | Allow 1–4 attempts to investigate a question, up to its lifetime in cycles. The effective limit is the smaller of this value and `team.exploration.idle_cycles`. |
| `lifetime_cycles` | Give each question 1–8 patrol cycles to reach an answer. |

Set `runs_per_cycle` to at least the initial number of scouts plus three.
The example has two scouts and six attempts. A probe is one scout's
attempt to answer a question. The patrol needs room for that probe, a
possible independent check and the report. Earlier checks take priority.
At most one probe can start per cycle. A failed attempt, an unresolved
claim or a dismissed lead prevents probing in that cycle. All work uses
the patrol's [existing limits](scout-patrols.md#set-the-clock-and-attempt-limits).

## Review the evidence

After a cycle finishes, inspect the report and agenda under the same
Server home.

```sh
nuo-server schedule show rust-release-discovery
nuo-server schedule agenda rust-release-discovery
```

The reviewer can include up to two questions in its report, each at most
384 UTF-8 bytes after whitespace normalization. The following response
assumes both keys appear in the evidence supplied for the report.

```json
{
  "report": "The release notes leave one compatibility question open.",
  "agenda": [
    {
      "question": "How does the language change affect projects using the new build setting?",
      "keys": ["compiler-change", "cargo-setting"]
    }
  ]
}
```

Each question must link two distinct, visible, accepted conclusions with
direct support from different initial survey domains. At least one
conclusion must be new or changed this cycle. The Server groups repeated
pairs of summaries over ten cycles, even if their keys or the question
wording change. With a strategy, grouping applies within each milestone.
Up to eight questions can be pending or under investigation.

Automatic starts additionally require citations on different hosts and
direct support from at least two survey domains for one of the conclusions.
Every attempt in the cycle must have succeeded, every subject must be
accepted and undisputed, and no leads may have been dismissed. You can
manually approve an eligible proposal that lacks this extra corroboration.
Separate hosts or roles cannot establish independence or factual accuracy.
Check the source pages yourself.

## Decide before the next cycle

When `open` is true, locate the question in `items`. Use its full
64-character lowercase hexadecimal `reference` in place of `REF`.
Use the current reference for each decision. The item `id` identifies
the question across cycles.

| Command | When to use it |
| --- | --- |
| `nuo-server schedule agenda rust-release-discovery REF approve` | Activate a `proposed` question. |
| `nuo-server schedule agenda rust-release-discovery REF reject` | Decline a `proposed` question. |
| `nuo-server schedule agenda rust-release-discovery REF stop` | End an `active` or `deprioritized` investigation. |
| `nuo-server schedule agenda rust-release-discovery REF clear` | Withdraw a pending decision before it takes effect. |

Check `pending` for your decision. For a proposed question, `will_start`
predicts whether the Server will activate it when it records the
**first attempt of the next cycle**. Approval cannot start an immediate
run or guarantee a probe in that cycle. Automatic activation is available
only at the first such opportunity after a proposal. Use `reject` to
prevent an automatic start. Clearing a pending rejection restores the
default decision. To allow more time, pause the patrol while the window
is open. Decisions survive a restart. The preview checks whether the
evidence will still be fresh at the earliest possible next attempt.
Evidence can expire during a pause. Review it again before resuming.

## Follow a question to its outcome

Inspect `team.agenda` in `schedule show` to see the effective
`probe_limit` and each item's `status`, `probes` and `result`. An
`active` item is ready for its first probe. A `deprioritized` item can
try again. By default, questions with fewer probes go first. A configured
[strategy](scout-strategy.md#track-spending-and-progress) ranks milestones
before applying that rule. Successive probes alternate between the two
supporting domains. A `blocked` question cannot run
while a supporting domain is absent or a supporting claim carries a
`disputed` or `irrelevant` rating. A previously verified answer that becomes
valid again also blocks newer questions for the same milestone.
The agenda preview accounts for pending [feedback](scout-learning.md),
[roster changes](scout-governance.md) and
[milestone revisions](scout-evolution.md). A revision that removes
a milestone prevents its open questions from starting. Clearing that
revision before the next claim restores the earlier agenda decisions.
You can still end a blocked question. Use `reject` if its `decision` is null or `stop`
if activation already took effect.

The scout receives the question and evidence as untrusted data. A
candidate answer needs a new finding and a different source page. A
separate reviewer must check the source and confirm that the finding
answers the question. The agenda cannot grant roles, tools or extra
attempts.

| Final status | Meaning |
| --- | --- |
| `resolved` | An independent review confirmed the proposed answer. |
| `exhausted` | The question reached its probe limit without a confirmed answer. |
| `expired` | The question reached its lifetime limit. |
| `invalidated` | Supporting evidence expired, changed, disappeared or needs review. |
| `rejected` | The owner declined the proposal. |
| `stopped` | The owner ended the investigation. |
| `superseded` | Another question satisfied the same milestone or a revision removed it. |
| `budget_spent` | A strategy or lifetime patrol limit prevents further probes. Inspect `strategy.limit`. |

On a subscribing patrol, `schedule agenda` shows `related` entries under
the same
[sharing permissions](scout-exploration.md#control-what-crosses-between-patrols)
as exploration. Both plans must be enabled and authorized in the same
session. The publisher must opt in and the subscriber must explicitly
name it. A matching statement from the same resource is `duplicate`.
A matching statement from a different resource is `complementary`.
The scout can receive a complementary clue with a new key and page
alongside the two local findings. Neither label independently verifies
the claim.
