# Workflow reliability trial · 2026-12-25

A disposable server and CLI used the local Command Code GOAT connection
with `deepseek/deepseek-v4.1-flash-fast` over Responses. Each run used
one new parent session and one schedule claim. Review used a synthetic
arithmetic change. Scout used its activated agents, a digest-pinned WASM
workflow, a 60-second cycle limit and the installed Web stdio tool.
No external search was needed.

| Schedule and reader configuration | Result | Tasks | Requests | Tokens |
| --- | --- | ---: | ---: | ---: |
| Review | Succeeded | 2 | 2 | 1,197 |
| Scout with reading disabled | Failed | 2 | 4 | 3,960 |
| Scout with native reader and 4,000-token limit | Missing announcement receipt | 2 | 4 | 7,094 |
| Same setup with task diagnostics | Truncated announcement, confirmed index | 2 | 4 | 7,222 |
| Scout with native reader and 8,000-token limit | Both confirmed and reviewed | 3 | 5 | 8,191 |

The native reader was a temporary loopback adapter. For each trial it
fetched the two public URLs in the sample plan before dispatch, removed
navigation, scripts and presentation markup, and served the resulting
text only for those exact URLs. The extracted bodies measured 10,486
and 4,288 bytes. The plugin still performed its own checks and truncation.
The final cycle recorded two confirmed receipts and an empty withheld list.
The two surveys took 3,849 and 3,609 ms and the reviewer took 1,595 ms.
The index may repeat the announcement. This trial establishes agreement
for one example and cannot establish independent sources or general accuracy.

All totals come from schedule charges. Parent initialization, external
page fetches and discovery are outside these totals. Pricing was unavailable
for the test route. Every cycle recorded incomplete cost. No financial
allowance was configured. Treat the USD amount as unknown.

## Reproduce the checks

Build both plugins and the matching server. Follow the Scout README to
activate the members and draft a fresh plan. Use a disposable session,
grant the two runtime IDs and allow Web. Set max_runs to 1. Select an
authorized reader and set `reader.max_tokens` under `[plugins.web]` in
agent.toml. Compare separate plans at 4,000 and 8,000. Inspect the owner
report, `app.charges`, and `app.state`. Results depend on extraction,
page changes and model behavior. Never grant a receipt for partial text.

The deterministic server test
`stalled_workflow_times_out_and_restart_respects_backoff` uses a held
provider response, a 30-second child limit and a 3-second cycle limit.
It checks timeout settlement, the 120-second failure gate and restart
without another claim. Run it with the built Review package in
`NUO_TEST_REVIEW_APP` and ignored tests enabled.
