# Scout strategy field trial · 2026-12-25

Keep approval for new milestones and agenda questions. The guided patrol
proposed a relevant change and applied it only after review. Neither of two
open-ended starts demonstrated a usable independent strategy revision. This
sample covers minutes on fixed historical documents and cannot establish
long-term reliability, general discovery rates or the value to an owner.

## Four cycles with a guided objective

The [plan](../../examples/scouts/strategy-trial.toml) gave the reviewer
a candidate ID, two evidence keys and a possible direction. The baseline
used the default Jina Markdown extraction. Two scouts checked the
[release announcement](https://blog.rust-lang.org/2025/02/20/Rust-1.85.0/)
and [edition guide](https://doc.rust-lang.org/edition-guide/rust-2024/index.html).
The reviewer proposed adding migration. The trial operator checked the
1.85.0 release and 2025-02-20 date, then approved the exact proposal.
In cycle 2 the announcement scout found the unsafe extern block requirement.
The operator approved the resulting question about the Cargo command.
Neither approval was an owner rating.

| Cycle | Attempts | Model requests | Reads | Survey claims | Repeats | Changed keys | Tokens |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 3 | 5 | 2 | 2 | 0 | 2 | 16,452 |
| 2 | 3 | 5 | 2 | 3 | 2 | 1 | 18,214 |
| 3 | 5 | 9 | 4 | 3 | 3 | 0 | 31,418 |
| 4 | 4 | 7 | 3 | 3 | 3 | 0 | 25,433 |
| Total | 15 | 26 | 11 | 11 | 8 | 3 | 91,517 |

All eight initial surveys returned usable observations. Three distinct
claims checked out against their assigned sources. Eight of eleven
observations (72.7%) matched a prior domain, key, summary and URL. The
last two cycles issued completion receipts with no repeated finding.
The total averaged 30,506 tokens per distinct survey claim, including
reports and unsuccessful follow-up work. Monitoring unchanged facts was
part of the task. This fraction alone cannot measure wasted work.

The [transition guide](https://doc.rust-lang.org/edition-guide/editions/transitioning-an-existing-project-to-a-new-edition.html)
places `cargo fix --edition` after `cargo update`. The cycle 3 investigator
received both steps. The verifier received a different rendering of the
same URL. Navigation took up most of its 4,000 estimated tokens and the
excerpt ended during the first step. The cycle 4 retry in the other domain
received the same clipped result as the verifier, confirmed by matching
SHA-256 digests. Both responses contained only whitespace. The missing
passage explains the lack of evidence. The response format failure may
have other causes.

The host kept the candidate out of knowledge and alerts, merged a
reworded question and stopped at the two-probe limit. Direct work took
three assignments, six requests and 19,758 tokens. One probe went
unconfirmed and the retry failed. Zero of one added milestones was
satisfied. Tokens per verified answer and owner usefulness are undefined.

## Open-ended starts

Two fresh parents had the same two survey domains. The owner asked for
one compatibility issue and the release version, left keys open and asked
the reviewer to choose its next step. There was no suggested addition,
question or research sequence.

* With an output limit of 1,800 tokens the announcement scout exhausted
  its limit without a usable answer. The report disclosed the missing
  coverage. No revision was proposed.
* At 3,600 tokens both surveys produced supported findings, including a
  warning about newly unsafe functions. One scout also nominated a lead
  despite the instruction to omit leads. The local adapter rejected the
  ensuing follow-up outside its allowed phases. The report exhausted its
  limit without usable text. The two accepted surveys remained visible.

Only one report was usable. A local restriction contributed to the second
test, so these observations cannot isolate the model's planning ability.
The guided proposal was relevant and grounded, but its direction came
from the owner. The change stayed unrated in all runs.

## Controlling page extraction

A prototype let the caller supply an exact passage locator. Its two-cycle
live run stopped when the announcement scout returned whitespace before
a question could be proposed. For a narrower comparison, the harness
replayed the original first two cycles, checked the proposal and question
against the original approvals and repeated the two initial surveys of
cycle 3 from recorded answers. Only the investigator, verifier and final
reviewer used the live model. Each investigator and verifier made its
own real Web call. The two checks shared a model and a publisher.

In that comparison the investigator passed the locator. The verifier
omitted it and received the same clipped bytes seen in the baseline.
The candidate stayed unconfirmed and the final report reached its output
limit without usable text. The prototype was removed.

The final implementation keeps extraction policy in the Web plugin.
The optional `reader.jina.exclude_navigation` flag requests removal of
navigation landmarks before Jina formats Markdown. On paired public reads
the command's first character moved from offset 9,278 to 1,293. The flag
defaults off, never applies to raw HTML and leaves the page budget alone.
The final comparison restored the original owner prompt and used the
same replay boundary with the flag on.

Both reads now contained the migration command and the tool receipts
matched byte for byte. The verifier confirmed the answer. The Server
resolved the question, credited one added milestone and delivered
`migration-command` exactly once. The subsequent report reached its
output limit and contained no text. The cycle correctly records
`report_failed` while retaining the evidence.

| Cycle 3 direct work | Requests | Tokens | Verified answers |
| --- | ---: | ---: | ---: |
| Baseline | 4 | 13,129 | 0 |
| Per-call locator prototype | 4 | 12,866 | 0 |
| Navigation excluded | 4 | 11,745 | 1 |

This comparison covers the probe and its verification. The 11,745 tokens
exclude earlier surveys, approvals and the failed report. A single
successful verification with replayed context cannot predict the yield
or cost of a fresh unattended patrol. Track report delivery separately
from discovery quality and retain manual approval.

## Metering and reproducibility

Each run used an empty workspace, disposable parent and the Server
scheduler, Scout and Reviewer roles and anonymous Jina reader. A local
adapter sent model requests to [Command Code](https://commandcode.ai/docs/provider)
using `deepseek/deepseek-v4.1-flash-fast`. It limited each assigned read
to its exact public URL, required one tool call, requested JSON for text
answers and denied additional phases. General search was off. The guided
runs had a 1,400 completion-token limit per request. The adapter recorded
provider finish reasons and presented text as completed to the Server.
The baseline cycle 3 report reached the upstream limit but was parseable.
A successful report does not imply full coverage.

| Run | Upstream requests | Web results supplied to the model | Tokens |
| --- | ---: | ---: | ---: |
| Four guided cycles | 26 | 11 | 91,517 |
| Open start, 1,800 limit | 5 | 2 | 17,803 |
| Open start, 3,600 limit | 5 | 2 | 19,442 |
| Prototype startup failure | 1 | 0 | 3,174 |
| Prototype, two cycles | 10 | 4 | 34,023 |
| Prototype, replay followed by live investigation | 5 | 2 | 17,829 |
| Navigation excluded, replay followed by live investigation | 5 | 2 | 16,817 |
| Total | 57 | 23 | 200,605 |

Provider usage totaled 172,252 prompt tokens and 28,353 completion
tokens. Each cycle's token count reconciled with the Server. Each listed
Web result matched a stored tool receipt by SHA-256. The table excludes
reader-only checks, synthetic startup and replayed turns. The startup
failure occurred while developing the prototype. A descriptor mismatch
disabled the plugin, both surveys failed locally and only the report
went upstream. The Server counts local requests, including rejected
and replayed ones. The adapter's upstream count excludes them. The
ledger marked costs incomplete. These token totals cannot establish
a currency amount or a subscription charge.

To repeat the measurements, use the [field procedure](../../how-to/scout-field-trial.md#follow-a-question-from-proposal-to-verification)
and [offline counter](../../../tests/scout_trial.py). The
[regression tests](../../../src/schedules/team/tests/trial.rs) load the
paused example, simulate both outcomes and test a successful retry after
a failed verification. They use controlled replies and no network.
