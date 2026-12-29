# ADR-0024 · Stable citations and survey evidence

Accepted 2026-12-25. Extends [ADR-0020](0020-scout-teams.md),
[ADR-0021](0021-scout-patrols.md) and [ADR-0023](0023-scout-governance.md).

## Context

A field trial showed two domains repeatedly reporting the same stable
fact from different public pages. The synthesis request carried only
one source. A change in urgency then switched that source, republished
the same fact and accelerated the patrol. Another survey contained good
observations and a nomination for a key assigned to a different domain.
Discarding the entire survey removed its primary citation.

An investigation needs to distinguish agreement on the wording, support
for an exact URL, and genuine factual verification. None implies the
other two. A source count alone cannot establish truth.

## Decision

Keep the existing finding format and one primary URL per accepted key.
Represent citation diversity in the [board](../../src/schedules/team/board.rs)
and in the bounded report context. Continue to use the same schedule row,
worker and model invocation. The Web plugin owns retrieval and the Server
owns interpretation of validated replies.

### Selection and replay

1. Conflicts, expired claims and retained disputes require independent
   review. A committed challenge immediately withholds that key from late
   subscribers while the cycle is still open. Only settlement can publish
   a replacement. Owner receipts remain unchanged.
2. In a patrol without a pending review, retain the prior primary citation
   when an initial survey supplied its exact normalized summary and URL
   again. Otherwise prefer higher priority, then the URL supported by
   more initial surveys, then the lexically first URL. A follow-up can
   trigger review but cannot displace a matching initial citation.
   Repetition leaves the verification clock intact.
3. Store the selector choice in the pre-cycle checkpoint. A missing
   `stable_citations` field selects the legacy behavior through the
   current cycle. New patrols and the next committed rollover enable
   stable selection. This preserves previously computed receipts and
   deadlines across upgrades. One-shot teams retain their selector.
4. Reserve the existing 32 KiB report budget for statuses, conclusions
   and complete opposing pairs first. Append alternate URLs grouped by
   their initial survey domains only for visible conclusions with the
   same normalized summary. Omit a whole group if it does not fit.
   Escaping counts toward the limit. The set of visible keys used to
   authorize proposals stays unchanged.

Exact summary and URL support still determines historical attribution,
focus, merge eligibility and automatic admission. Alternate citations
grant no new authority. The full board remains available to the owner.

### Observations and optional leads

Parse and validate the complete survey before using any evidence.
Unknown domains, malformed keys, duplicate nominations, nominations
without any findings, invalid findings and size or schema violations
still fail the survey. A syntactically valid nomination can reference a
key absent from that nonempty survey. Reject it during reduction against
the originating survey, even if another domain already submitted that
key. Keep its valid observations. Count the dismissal by domain, withhold
the nomination from routing and deferred work, and disable automatic
admission for that cycle. Explicit review remains available.

### Measurement

Derive [source counts](../../src/schedules/team/sources.rs) from the
initial survey observations. Count agreement by normalized summary and
URL repetition by exact URL. Normalize host case, terminal DNS dots and
IPv6 representations and ignore ports. A host count cannot detect common
publishers, aliases, mirrors or copied material. Verification results can
determine which summary prevailed but never contribute a survey vote.

Keep current details in `schedule show`. After a complete survey wave
store numeric totals alongside the other ten-cycle summaries. Historical
totals are bounded against the roster that ran that cycle. Older receipts
and cycles cut short before coverage can omit totals. No extra page
content or raw model transcript is persisted for measurement.

## Alternatives and consequences

Ignoring URL changes entirely would hide the loss of a source. Storing
every page across cycles would require retention and access policies
outside the patrol's scope. Keeping one primary identity plus bounded
alternate citations avoids both problems. Reports may still omit
citations under context pressure. Different wording still requires
review even when humans would consider two statements equivalent.

The [field trial](../how-to/scout-field-trial.md),
[citation regression tests](../../src/schedules/team/tests/citations.rs),
[long-running simulation](../../src/schedules/team/tests/endurance.rs)
and [Web integration test](../../tests/e2e/schedules/web.rs) cover
the resulting boundaries.
