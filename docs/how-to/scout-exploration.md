# Explore and share new findings

Use [exploration.toml](../examples/scouts/exploration.toml) to follow a
new question after the regular surveys finish. In the example, one patrol
checks Rust releases. A second patrol looks for migration work. If the
first team discovers a compiler change and its reviewer confirms it, the
second team can look for a related build step on another page. Each team
keeps its own schedule, knowledge and spending allowance.

## Start the two paused patrols

1. Follow the [patrol setup](scout-patrols.md#set-up-the-paused-example)
   to configure the model, Web tools, `scout` and `reviewer`. Merge
   `exploration.toml` into `server.toml`. Keep one `[collaboration]` table
   and preserve any existing grants you need. Leave both plans disabled.
2. Complete a turn in a parent thread with `spawn_agent`, `search_web`
   and `read_url`. Find its full ID with `nuo thread ls --json`. Replace
   **both** session placeholders with that same ID.
3. Run the commands below under the same Server home. Check that both
   plans are paused and review their budgets before enabling them.

```sh
nuo-server schedule show rust-release-discovery
nuo-server schedule show rust-upgrade-impact
```

Set `enabled = true` on `rust-release-discovery` first. Keep the Server
running. The first cycle is due immediately. To test sharing, wait until
`team.exploration.latest.outcome` is `verified` and the cycle completes
successfully, then enable `rust-upgrade-impact`. You can also start both
at once. Each patrol runs on its own clock and can work from local evidence
while the other has nothing to share.

Exploration requires [patrol planning](scout-planning.md). An empty
`[schedules.team.exploration]` table enables local exploration. Omit the
table to leave it off. The exploration settings are part of the plan's
identity. To change them after a run, pause the affected plan and use a
new ID. Update dependent plans together. Each new ID starts a fresh ledger
and budget.

To restrict exploration to questions that connect two accepted findings,
enable the [research agenda](scout-agenda.md) before the first run.
The selection rules below describe exploration with the agenda disabled.

## Leave room for a discovery

Each example patrol allows six attempts per cycle and 36 across its
lifetime. The two initial surveys use two attempts. Disputes, rechecks
and ordinary follow-ups take priority. The Server starts **at most one
exploration per cycle** and needs three attempts left under both limits
for the scout, a possible independent check and the report. With two
scouts the smallest cycle that can explore has five attempts. With six,
one extra check can run first.

The earlier work must have succeeded and the team must have a fresh
eligible clue. Unresolved subjects and dismissed nominations also block
exploration for this cycle. An empty search or a duplicate skips the
independent check.
Each attempt can involve several model requests and tool calls. Review
the [spending thresholds](scout-patrols.md#decide-whether-to-use-cost-thresholds)
for each plan separately. A cost stop can interrupt the sequence.

## Follow a clue through review

1. The Server groups eligible local findings by normalized summary.
   Different keys with the same summary share one topic. By default the
   Server favors topics that have gone longest without exploration.
   [Patrol learning](scout-learning.md) can adjust this order using owner
   feedback and past reviews. On a tie the Server favors a shared clue,
   then high priority, then the first key in lexical order.
   Local evidence takes precedence over a shared copy of the same
   topic. The first active domain handles shared clues. The assigned scout
   receives the selected finding as untrusted evidence.
2. The scout may return one finding or an empty list. A candidate needs a
   new key, a distinct summary and a different source page. The Server
   checks the clue, the current board and retained knowledge, including
   previous versions. It collapses whitespace in summaries. For page
   comparison it ignores URL fragments, host capitalization, a trailing
   host dot and an explicit default port. Equivalent IPv6 spellings also
   match. Path case and query strings still matter.
3. A separate reviewer receives the candidate and must independently
   check the primary source. The key, normalized summary and exact URL must
   match. A correction or an empty answer leaves the discovery unconfirmed.
   Only a confirmed candidate can enter the board, report evidence, knowledge
   and alerts.

**Verified means the reviewer agreed with the scout.** Both may rely on
the same source or model. The Server compares fields and cannot establish
the truth of a claim or detect every paraphrase. Check the cited pages
before acting.

## Control what crosses between patrols

| Exploration field | Default | Effect |
| --- | --- | --- |
| `idle_cycles` | `2` | After 1–8 consecutive explorations of a topic without a verified discovery, the topic becomes dormant. |
| `publish_verified` | `false` | Allows another eligible patrol to use this patrol's verified discoveries. |
| `share_from` | Omitted | Names one publishing patrol whose discoveries may seed local exploration. |

The direction in the example is `rust-release-discovery` →
`rust-upgrade-impact`. The subscriber can use a finding as a clue. It
must produce and verify a different finding to add anything to its own
knowledge. Sharing cannot trigger a run, grant a tool, transfer budget
or pass along a report as instructions.

The publisher must have a distinct, unique ID in the same parent session
and explicitly set `publish_verified = true`. Forward references work.
Sharing loops are invalid. Both plans must be enabled and their roles
granted when sharing occurs. Pausing the publisher leaves the configuration
valid and suspends sharing. The Server checks the selected clue again
before dispatch, including after waiting for a child slot.

Only discoveries from successfully completed cycles qualify. The finding
must still match the publisher's current knowledge and be free of pending
disputes. Its age must be below **both** patrols' `recheck_after_secs`
limits. In this example the shorter limit is three days. Time starts when
the original exploration review finishes. Look for `discovery.evidence_at`
in that cycle's exploration entry. Later surveys cannot renew it. Sharing
also ends when a later review changes the verification time or when
that cycle leaves the publisher's ten most recent cycles.

## Inspect the outcome

Run the two `schedule show` commands again and check `nuo-server schedule inbox`.

| Field in `show` | What to check |
| --- | --- |
| `team.exploration.latest` | Most recent exploration in retained cycles. A shared clue records the publisher in `seed.origin.schedule`. |
| `team.exploration.window` | Explorations attempted and verified over the latest ten cycles. |
| `team.exploration.topics` | Local topics, aliases, assigned domains, idle counts and active or dormant status. |
| `team.cycles[].exploration` | A particular cycle's clue and outcome, when exploration ran. |
| `team.knowledge`, `team.completion.report` | Accepted findings, their sources and the latest report. |
| `team.remaining`, `team.usage` | Remaining lifetime attempts and cumulative model usage. |

The topic list includes the current board during a cycle. The pending
work preview uses local evidence. A shared clue can change the choice
when the worker claims its next attempt.

An outcome of `empty` means the scout found nothing new. A `duplicate`
failed the novelty checks. A `failed` exploration ended unsuccessfully
and an `unconfirmed` candidate lacked matching review. These outcomes
count toward dormancy. Cycles that skip the topic add no idle count.
As old attempts leave the ten-cycle window, a dormant topic can become
eligible again if the evidence remains current.
