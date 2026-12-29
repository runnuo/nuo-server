# Public-source scout trial · 2026-12-25

Two disposable patrols ran for two live cycles each. One exposed a
duplicate change. The other added an assignment after approval and
exposed a failed survey. Offline replay verifies the final correction.
The runs share an example subject but used different prompts and builds,
so their measurements do not establish a model quality trend.

## Scope

* A fresh local Server home and empty parent were used per patrol.
  A local seed reply created each durable parent. The Server restarted
  between cycles and waited for the 60-second deadline.
* The Server dispatched the Scout and Reviewer roles through the
  installed Web plugin. Searches were disabled. The reader used
  anonymous Jina requests for three specified public Rust pages.
* An isolated loopback adapter passed only the scheduled assignment,
  tool request contract and bounded public evidence to
  `deepseek/deepseek-v4.1-flash-fast` through the
  [Command Code Provider API](https://commandcode.ai/docs/provider).
  It required one read per survey, validated the exact URL and passed
  up to 3,900 characters of the returned page to the model. The model
  produced the tool calls, observations, reports and proposals. This
  exercised the real scheduler and tool chain with a restricted
  adapter. It did not test the native GOAT provider plugin, unrestricted
  browsing or a private workspace.
* The first connection attempt received three HTTP 403 responses
  before generation. The successful runs used an explicit client
  identifier. No token counts were supplied for the refusals.

## Measurements

| Patrol and cycle | Attempts | Successful model requests | Tokens | Elapsed | Result |
| --- | ---: | ---: | ---: | ---: | --- |
| A · 1 | 3 | 5 | 7,207 | 11.09 s | Two sources agreed, report cited only one |
| A · 2 | 3 | 5 | 8,540 | 15.38 s | Same sources, changed priority and duplicate alert |
| B · 1 | 3 | 5 | 8,833 | 14.63 s | Both citations reported, migration coverage proposed |
| B · 2 | 4 | 7 | 12,484 | 16.14 s | New domain reported the upgrade command, announcement survey failed |
| Total | 13 | 22 | 37,064 | | Nine public reads and four synthesis calls |

Cycle elapsed time runs from the first claim to report settlement,
excluding daemon startup and the wait between cycles. The median
upstream request took 2.28 seconds, measured at the adapter from request
start through response decoding. The model reported 29,385 prompt
tokens and 7,679 completion tokens. The public model catalog did not
supply a price. The ledger marked cost incomplete. No currency amount
or subscription debit can be inferred.

## Evidence and corrections

The [Rust announcement](https://blog.rust-lang.org/2025/02/20/Rust-1.85.0/)
and [edition guide](https://doc.rust-lang.org/edition-guide/rust-2024/index.html)
agree on 1.85.0. Both are Rust project publications. The two hostnames
provide distinct citations but do not demonstrate editorial independence.

Patrol A repeated the release key once as a high-priority change even
though the page set and factual summary were identical. Only a priority
changed. The fix retains a still-supported primary URL and includes
matching alternate citations in the report budget. The deterministic
[priority regression](../../../src/schedules/team/tests/citations.rs)
tests both priority drift and actual disappearance.

Patrol B additionally requested a concrete compatibility impact. The
announcement survey identified the new requirement for unsafe extern
blocks. The reviewer proposed the predeclared migration assignment. The
test harness explicitly approved it through the CLI after checking the
candidate, impact evidence and two-host release support. Automatic
admission remained disabled. The post-restart survey found
`cargo fix --edition` in the [migration guide](https://doc.rust-lang.org/edition-guide/editions/transitioning-an-existing-project-to-a-new-edition.html).

That same cycle's announcement survey included two valid findings and
a lead for the migration key that it had not reported. The live build
rejected the entire survey. With the primary citation unavailable, the
release key appeared again alongside the new migration key. The report
correctly described missing coverage. A completed report alone therefore
does not establish that every survey succeeded.

The final [two-cycle replay](../../../src/schedules/team/tests/citations.rs)
uses the observed survey fields with controlled reports, elapsed time
and usage. It retains both release sources, dismisses one nomination
and emits only the migration key on the second cycle. The correction
was verified offline. The live sample is too small to estimate a general
false-positive rate. The separate [40-cycle simulation](../../../src/schedules/team/tests/endurance.rs)
checks deterministic recovery and accounting using synthetic data.

See the [field procedure](../../how-to/scout-field-trial.md) and
[ADR-0024](../../adr/0024-scout-citations.md).
