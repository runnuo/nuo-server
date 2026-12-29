# Fixed-source scout trial · 2026-12-25

Two identical page reads deferred one scheduled round without model
inference. The next deadline forced a full investigation even though
both pages were still stable. The Server kept the original evidence
timestamps through the deferral and published neither finding twice.

| Deadline | Action | New attempts | Web reads | Model requests | Tokens | Changed keys |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| Start | First surveys and report | 3 | 2 | 5 | 9,218 | 2 |
| +60 s | Compare pages and defer | 0 | 2 | 0 | 0 | 0 |
| +120 s | Mandatory surveys and report | 3 | 2 | 5 | 9,931 | 0 |
| Total | Two completed cycles | 6 | 6 | 10 | 19,149 | 2 |

## What ran

The [paused example](../../examples/scouts/watch-trial.toml) ran in a
disposable instance with an empty workspace, a fresh parent session and
the Scout and Reviewer roles. The scouts read the
[Rust 2024 overview](https://doc.rust-lang.org/edition-guide/rust-2024/index.html)
and the [migration guide](https://doc.rust-lang.org/edition-guide/editions/transitioning-an-existing-project-to-a-new-edition.html).
The Web plugin used anonymous Jina Markdown extraction with navigation
excluded. Search was off. The two documents share one publisher.

A local adapter sent live requests to Command Code using
`deepseek/deepseek-v4.1-flash-fast`. It required one read of the assigned
URL per survey, requested JSON answers and set a limit of 1,750 completion
tokens per request and ten requests overall. No recorded answers were
replayed. The adapter's URL restrictions are specific to this experiment.
The watch policy alone does not constrain the model's tool grants.

## What the ledger showed

The first cycle took 10.1 seconds and recorded two complete pages. The
next deadline moved from `checking` to `deferred` in 2.51 seconds.
Attempts, usage, board, knowledge, cycle history, latest change and
completion remained identical across the comparison. The next check
stayed on the original minute boundary.

With `max_deferrals = 1`, the third deadline started surveys immediately.
Both produced the original domain, key, summary and URL. The second
report succeeded in a cycle lasting 9.8 seconds. The latest change still
pointed to attempt 3, and the plan finished at attempt 6 with one check,
one deferral and no further work scheduled. The
[offline counter](../../../tests/scout_trial.py) reconciled the two
settled snapshots with the provider totals.

## Limits

The two comparison reads still used the reader. The model ledger marked
pricing incomplete. This trial measures requests and tokens, without a
currency estimate or a projection of long-term savings. A cached page,
omitted content or an update between reads can hide a change.

Both live reports succeeded. The [failure tests](../../../src/schedules/team/tests/fallback.rs)
exercise the separate evidence receipt when the host records
`report_failed`. A parseable answer can still be incomplete if a
provider reaches its generation limit. The
[watch tests](../../../src/schedules/team/tests/watch.rs) cover a changed
page, unavailable results, restart, expiry and an owner challenge during
comparison. See the [operator guide](../../how-to/scout-watch.md) for
setup and limits.
