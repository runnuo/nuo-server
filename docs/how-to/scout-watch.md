# Check fixed pages before running a scout patrol

Choose this mode when one public page per scout covers everything that
must wake the patrol. The Server can postpone an entire wave when the
pages are unchanged. For discovery across search results, changing
rosters or incoming leads, keep the usual [patrol](scout-patrols.md).

## Run the bounded example

Follow the [disposable field setup](scout-field-trial.md#prepare-a-disposable-instance)
with [watch-trial.toml](../examples/scouts/watch-trial.toml). Use a Web
plugin with a working Markdown reader. To avoid long sidebars with Jina,
follow the [reader setup](scout-field-trial.md#follow-a-question-from-proposal-to-verification).
Use an empty workspace, a fresh parent and the matching Agent and Server.
Preserve any existing grants. Set the full durable session ID and check
the paused plan with `nuo-server schedule show edition-watch`.

Enable the example when ready. It has two scouts, six model assignments
in total and a 60-second base clock. Each assignment can issue several
model requests. The watch adds the following settings.

```toml
[schedules.team.watch]
max_deferrals = 1

[[schedules.team.watch.sources]]
domain = "edition"
url = "https://doc.rust-lang.org/edition-guide/rust-2024/index.html"

[[schedules.team.watch.sources]]
domain = "migration"
url = "https://doc.rust-lang.org/edition-guide/editions/transitioning-an-existing-project-to-a-new-edition.html"
```

Inspect the plan after each deadline.

```sh
nuo-server schedule show edition-watch
nuo-server schedule inbox
```

1. The first two surveys and the report use three attempts. Check for
   `observed_pages = 2` and `status = "baseline"` under `team.watch`.
2. At the next deadline a qualifying wave allows one check of each
   page. On a match, expect `status = "deferred"`, `checks = 1`,
   `total_deferrals = 1` and a new `next_due`. Attempts, model usage,
   evidence timestamps and alerts stay unchanged.
3. At the third deadline the deferral cap forces a fresh wave without
   an extra page comparison. Look for `status = "refresh"`, six total
   attempts and a finished plan. A changed or unavailable source starts
   the second wave earlier.

For an offline count, save the JSON output of `schedule show` once per
completed cycle. Keep these files private. A deferred deadline still
shows the previous cycle, so omit that snapshot from the inputs.

```sh
python3 tests/scout_trial.py 1.show.json 2.show.json
```

Compare the cumulative `watch` counters and per-cycle model usage with
the [field measurements](../dev/internals/scout-watch-trial-2026-12-25.md).

## Interpret the check

A watch needs a patrol with a fixed roster, one distinct URL per domain
and `max_deferrals` from 1 through 24. Omit `team.governance` and
`team.exploration.share_from`. Use a new schedule ID when changing
the source set, ordering or limit.

Only use public, stable HTTPS URLs. Use lowercase `https://`, ASCII,
at most 2,048 bytes, no credentials, query or fragment. Never put private
information in paths. The full URLs appear in policy, prompts, reader
requests and potentially citations. The watch policy limits automatic
checks. It does not restrict other URLs a role is authorized to visit.

A survey must make exactly one matching `read_url` call using standard
Markdown extraction, return a complete article and cite the declared
URL. Unrelated tool calls, incomplete output and missing findings prevent
deferral. The comparison covers the reader, requested URL, title and
returned Markdown. Changes outside that representation can be missed.
A changing timestamp or menu can cause a fresh survey.

| `team.watch.status` | Meaning |
| --- | --- |
| `waiting` or `baseline` | Awaiting the first claim or collecting initial evidence |
| `checking` | A page comparison was reserved. A restart with this status runs a full survey. |
| `deferred` | All page digests matched. The next check uses the base clock. |
| `changed` | A page digest differed. A fresh wave determines whether any finding changed. |
| `unavailable` | A receipt was missing or a page could not be compared reliably. |
| `work_due` | Further work or evidence age requires a fresh wave. |
| `interrupted` | A reserved check lost its result and the patrol resumed with a full wave. |
| `refresh` | The consecutive deferral limit was reached. |

The host checks the previous wave and owner decisions before deferring.
Open questions, proposed changes, missed or disputed evidence, reviews,
probes or a failed report require another full wave. Evidence must stay
valid through the next check. Independent review and spending limits
continue to apply. A deferred check does not advance cycle-based
exploration or seal owner decisions.

`checks` counts reserved comparison batches, including interrupted ones.
Each batch uses at most one additional tool invocation per configured page.
Reader charges are separate from the model ledger. The watch never adds
a model retry. `consecutive_deferrals` resets on a full wave and
`total_deferrals` is cumulative.
