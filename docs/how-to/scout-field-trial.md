# Check a scout patrol against public sources

Use [field-trial.toml](../examples/scouts/field-trial.toml) for two
short cycles on a historical release with published answers. The trial
checks whether the team can cite two pages, notice a coverage gap, add a
domain with approval and avoid repeating an old alert. It starts paused
and leaves automatic approval off.

## Prepare a disposable instance

1. Follow the [team setup](scout-teams.md#start-a-paused-trial) in a
   separate Server home with an empty workspace and a fresh parent.
   Install and approve the Web tool and the Scout and Reviewer roles.
   Use a model that supports tool calls. Do not include personal or
   project material in the parent.
2. Select a working reader. For anonymous Jina reads and no general
   search, put the following in the test home's `agent.toml`. A hosted
   reader receives the requested URL. Avoid loading existing Web tokens
   into the test environment.

   ```toml
   [plugins.web]
   "search.provider" = "disabled"
   "reader.provider" = "jina"
   timeout_secs = 30
   ```

3. Copy the example into the test home's `server.toml`. Replace the
   session placeholder with the full durable parent ID. Verify the
   paused state with `nuo-server schedule show rust-edition-trial`.
   The plan allows four attempts per cycle and seven in total. An
   attempt can include more than one model request. Set an appropriate
   provider spending cap before enabling.
4. Set `enabled = true`. The prompt requests one read per survey.
   **This is a model instruction.** Neither the TOML nor the role
   enforces an outbound URL allowlist. Where strict controls are
   required, enforce the three exact public URLs and request budget at
   the tool or transport boundary.

## Run two cycles

After the first report, inspect the current evidence and roster preview.

```sh
nuo-server schedule show rust-edition-trial
nuo-server schedule review rust-edition-trial
```

The next cycle starts 60 seconds after settlement. Pause the plan during
review if you need more time. Compare the `edition-release` claims with
the [Rust announcement](https://blog.rust-lang.org/2025/02/20/Rust-1.85.0/)
and the [edition guide](https://doc.rust-lang.org/edition-guide/rust-2024/index.html).
Both should identify Rust 1.85.0. Inspect `edition-impact` for a concrete
migration concern backed by the announcement.

If the report proposes `migration` and its reasoning is supported by the
evidence, use the exact full reference from `review`.

```sh
nuo-server schedule approve rust-edition-trial REF
```

Check that `next_roster` contains three domains and `active` still has
two. Optionally restart the Server now to test recovery. Resume a paused
plan. If the reviewer offers no eligible addition, record that outcome.
An unchanged roster is valid. Review [governance](scout-governance.md)
for the full decision rules.

After the second settlement, inspect the ledger and retained alerts.

```sh
nuo-server schedule show rust-edition-trial
nuo-server schedule inbox
```

A successful expansion consumes three attempts in the first cycle and
four in the second when no extra checks are needed. Look for a committed
revision of 1 and a migration finding that identifies `cargo fix --edition`
from the [transition guide](https://doc.rust-lang.org/edition-guide/editions/transitioning-an-existing-project-to-a-new-edition.html).
Check the tool receipts separately if proving actual retrieval matters.
Model-supplied citations alone cannot prove a page was fetched.

## Interpret the measurements

* `team.sources.KEY` counts initial survey domains that actually reported
  the key. Matching compares normalized summaries. Rejection counts a
  different summary only after a conclusion exists. A pending review
  leaves both counts at zero. Follow-ups, history and reviewer replies
  cannot increase the initial survey count.
* `distinct_urls` uses exact strings. `distinct_hosts` ignores case,
  trailing DNS dots and ports. `same_url`, `same_host` and
  `multiple_hosts` describe supporting citations. Even two hosts can
  share a publisher. `independence` therefore remains `unknown`.
  Inspect `team.board.KEY` for the claims behind each count.
* `team.cycles[].sources` retains totals for complete waves. Each
  observation counts once as `matching`, `dissenting` or `unresolved`.
  `multi_host_keys` counts subjects. `repeated_urls` counts matching
  observations beyond the first citation of a URL within each subject.
  `dismissed_leads` counts unsupported nominations. Per-domain counts
  for the current wave appear in `team.dismissed_leads`.
* Check `team.cycles[0].changed` against the prior sources and wording.
  If both release pages and the same summary are still present, a
  priority change alone must not republish `edition-release`. A newly
  verified migration command should appear. Completion receipts may
  be present even when there are no changed keys.
* Check `history[].outcome` and `team.planning.reason` alongside the
  report. A report can succeed despite failed coverage. Compare
  `team.usage.requests` and `tokens` to the provider's usage. Treat
  `cost_nano_usd` as unknown when `incomplete` is true. External tool
  charges remain separate. Count useful findings and false alerts only
  after checking the original sources.

## Follow a question from proposal to verification

Use [strategy-trial.toml](../examples/scouts/strategy-trial.toml) in a
fresh disposable home with the same setup. It starts paused. The plan
allows five assignments per cycle, 17 in total and two migration probes.
The owner names a possible addition and the kind of question to investigate.
This measures execution under guidance. To test initiative separately,
remove those suggestions before creating a different patrol.

For the guide's long sidebar, add the following field to the existing
`[plugins.web]` section in the disposable home's `agent.toml`. Check
that the installed Web plugin advertises the field. Keep it off to
reproduce the baseline.

```toml
"reader.jina.exclude_navigation" = true
```

This asks Jina to remove navigation landmarks from Markdown for both
investigators and reviewers. It applies to all pages read with this
configuration and can hide useful links on index pages. Check the tool
receipts. The 4,000 estimated token limit still applies.

1. Replace the session placeholder, enable the plan and wait for the
   first settlement. Save the projection before another cycle starts.
   Pause between cycles if you need more time.

   ```sh
   nuo-server schedule show adoption > 1.show.json
   nuo-server schedule strategy adoption
   ```

2. Check the release and dateline against both publications. If the
   proposed addition uses those keys and addresses the migration gap,
   approve its full reference. After the second settlement, inspect
   the compatibility change and the question it supports.

   ```sh
   nuo-server schedule strategy adoption REVISION_REF approve
   # After cycle 2
   nuo-server schedule show adoption > 2.show.json
   nuo-server schedule agenda adoption
   ```

3. Only approve a supported migration question. A missing proposal or
   failed survey is a valid outcome. Record it and skip the corresponding
   approval. After each further settlement, save another numbered snapshot.

   ```sh
   nuo-server schedule agenda adoption QUESTION_REF approve
   # After cycle 3
   nuo-server schedule show adoption > 3.show.json
   nuo-server schedule strategy adoption
   nuo-server schedule inbox
   ```

4. Check the probe and the separate verification against the
   [transition guide](https://doc.rust-lang.org/edition-guide/editions/transitioning-an-existing-project-to-a-new-edition.html).
   A candidate alone must leave the milestone open. Inspect the
   [evaluation](scout-evaluation.md) for direct usage and the question
   status before deciding whether to wait for a retry. Pause the plan
   when finished. Keep the snapshots private as they include session
   details and model output.

Run the [offline counter](../../tests/scout_trial.py) from the Server
checkout. Pass one settled snapshot per cycle in order, starting at 1.

```sh
python3 tests/scout_trial.py 1.show.json 2.show.json 3.show.json
```

It checks attempt continuity and reconciles cycle usage with the ledger.
A repeat matches an earlier survey's domain, key, summary and URL exactly.
Changed keys count published changes across cycles. Count actual page
reads separately and check their contents before crediting a discovery.
See the [measurements and limits](../dev/internals/scout-strategy-trial-2026-12-25.md).

## Repeat the regression checks offline

```sh
cargo nextest run --locked -p nuo-server --lib -E 'test(team::tests::trial::) | test(team::tests::citations::) | test(team::tests::endurance::) | test(team::board::sources::)'
```

The [two-cycle replay](../../src/schedules/team/tests/citations.rs)
uses observations from the field trial and controlled reports. It
checks that one unrelated nomination is dismissed and that the only new
key is the migration command. The [40-cycle test](../../src/schedules/team/tests/endurance.rs)
uses synthetic replies and virtual time. It compares 220 attempts in
each of two execution orders, including SQLite recovery, review,
roster changes, bounded history and metering.
