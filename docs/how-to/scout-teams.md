# Run a scout team

Use the [Rust release team](../examples/scouts/team.toml) to check a
compiler upgrade and its impact on Cargo. Two scouts survey the release
independently. A separate reviewer checks disagreements and writes one
final report. The team shares one schedule, one durable parent thread and
one attempt budget.

For a single scout that chooses its next topic and delay between runs,
see [Give a scout a bounded research goal](goal-scouts.md).
To repeat team surveys and recheck earlier findings, see
[Run a recurring scout patrol](scout-patrols.md).

## Start a paused trial

1. Follow the [setup steps](goal-scouts.md#set-up-a-paused-trial) to
   configure a model and Web tools and install the
   [Scout](../examples/scouts/scout/role.toml) and
   [Reviewer](../examples/scouts/reviewer/role.toml) packages. Use reviewer
   version `0.0.2` from this example. The older sample assigned synthesis
   to the scout. Check an existing installation before replacing it and
   start a new parent runtime after updating its role packages.
2. Merge [team.toml](../examples/scouts/team.toml) into the Server's
   `server.toml`. Keep `enabled = false` and a single `[collaboration]`
   table. Include both `scout` and `reviewer` in `spawn`. An explicit
   list replaces the defaults, so preserve any other grants you need.
3. Start a developer thread with the new grants and complete a turn.
   The parent needs `spawn_agent`, `search_web` and `read_url`. Use
   `nuo thread ls --json` to find its full ID and replace
   `REPLACE_WITH_DURABLE_SESSION_ID` in the plan.
4. Run `nuo-server schedule show rust-release-team` under the same Server
   home. Check the session ID, `paused` state and six-attempt limit.
   Set `enabled = true` when ready. Keep the Server running. Each attempt
   can involve several model calls and web requests.

The team runs once. Without `at`, it starts as soon as it is enabled.
To delay the start, set a whole-second timestamp with an offset such as
`at = "2027-01-15T08:00:00+08:00"` in `[[schedules]]`. Omit `every_secs`,
`on_event`, `on_change`, `cooldown_secs` and `goal`.

## Divide the work

Use one `[[schedules.team.scouts]]` entry per domain. Choose 2–8 distinct
labels of 1–48 ASCII letters, digits, hyphens or underscores. The labels
describe research topics. Web tool permissions govern network access.

Several domains can use the same read-only role. In this example both
`compiler` and `cargo` use `scout`. The schedule's top-level `role` is
`reviewer` and must differ from every scout role. Grant the host permission
to spawn all these roles. The `debug` and `title` roles are unavailable.

Set `tracking` and `max_runs` explicitly. Allow at least one attempt per
scout plus one for the final report, up to 32 total. The example reserves
two attempts for surveys and one for the report. That leaves up to three
for follow-ups and independent reviews. When no eligible work remains,
the reviewer writes the report early.

## Follow a finding from survey to review

The Server dispatches the first surveys concurrently as permissions and
[concurrency limits](execution-limits.md) allow. Each scout receives its
own assignment and works independently. The Server adds the required
response format. This illustrative reply uses a fictional release.

```json
{
  "findings": [
    {
      "key": "rust-stable",
      "summary": "Rust 9.8.7 was released on 2099-01-01.",
      "url": "https://example.org/releases/9.8.7",
      "priority": "normal"
    }
  ],
  "leads": [{"key": "rust-stable", "domain": "cargo"}]
}
```

Each survey can return up to three [findings](scout-events.md#track-evidence-and-select-alerts)
and three leads. Both arrays are required and may be empty. Each lead
must name a domain in this team and a key in that scout's current reply.
Each scout can propose a given key once. For an otherwise valid, nonempty
survey, a lead without a finding in that same reply is discarded and
counted under `team.dismissed_leads` by domain. A finding supplied by
another survey cannot justify it. An unknown domain, duplicate key,
invalid shape or lead from an empty survey still fails the whole reply.

After all surveys settle, the Server groups findings by key. Use stable
keys and consistent wording for shared subjects. Different summaries after
whitespace normalization count as a disagreement, even for paraphrases.
Identical normalized summaries can cite different URLs without a dispute.

The Server ranks disputed keys first. It breaks ties by the highest
priority reported for each key, then by the number of leads supporting
that key, then by key in lexical order. It assigns at most one ordinary
follow-up per key to the domain with the most votes. Ties favor the domain
with fewer assignments, then the first label in lexical order.

A disputed key goes directly to the independent reviewer. A follow-up
that uncovers a new disagreement can also trigger review. Each key gets
at most one independent review. Both kinds of check can return only the
assigned finding or `{"findings":[]}` when verification fails. An unresolved
dispute stays visible on the board and is excluded from downstream changes.

## Inspect the report and its evidence

```sh
nuo-server schedule list
nuo-server schedule show rust-release-team
nuo-server schedule inbox
```

While the team runs, `active` lists outstanding claims. The newest claim
number appears first in the settled `history` array. Use `show` to inspect
all retained evidence. Check `team.remaining` for
unused attempts and `team.deferred` for keys that did not receive an
assignment. Look up a subject such as `team.board.rust-stable.status`.

| Status | Meaning |
| --- | --- |
| `reported` | One domain supplied the finding. |
| `corroborated` | At least two domains agree on the normalized summary. |
| `disputed` | Conflicting summaries remain unresolved. |
| `resolved` | An independent review supplied a conclusion for a dispute. |

The final reviewer receives coverage, statuses and a bounded selection of
evidence. A 32 KiB limit applies to the escaped evidence JSON. Unresolved
claims are included in opposing pairs where space permits. The input flags
omitted evidence and distinguishes empty checks from confirmed findings. It returns only a report object, such as
`{"report":"The Cargo migration remains unverified."}`.
The report must be nonblank and at most 4,096 UTF-8 bytes. Inspect
`team.completion.report` and `team.completion.reason`. A valid final
report gives `completed`. If the report attempt fails, look for
`report_failed` and review the evidence directly. Two domains can rely on
the same source. Even independent review cannot guarantee accuracy.
Check the original sources before acting.

The change set available to downstream plans includes up to 12 findings
in priority order and at most 12 KiB of encoded data. With
`tracking = { notify = "high" }` or `"all"`, the team posts a single
terminal inbox item when the report attempt ends. Use `"off"` to suppress
notifications. To [acknowledge the item](scout-events.md#run-the-example),
use the actual attempt number in the inbox. A team can finish before
attempt 6.

To pause, set `enabled = false`. Failed, cancelled and interrupted attempts
count against the shared budget. A restart preserves spent attempts and
does not replay them. You can edit `enabled`, `timeout_secs` and
`tracking.notify` in place. Use a fresh schedule ID for any other change
or to run the team again.
