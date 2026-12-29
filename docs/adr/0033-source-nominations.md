# ADR-0033 · Source nominations and publisher identity

Proposed 2026-12-25. Follows [ADR-0032](0032-agent-and-app-boundaries.md).

## Context

A model can invent a citation. Two URLs can also share a publisher or repeat
a common primary source. Counting links rewards repetition. A general-purpose
host has no basis for selecting a research topic or assigning publisher IDs.

## Decision

The host attaches a URL and content digest only after a single complete
typed reader call. It can check literal string occurrence without sending
article contents to a guest. Scout requires a matching URL and a verbatim
summary. Its bounded state keeps the domain, normalized URL, digest, claim,
observation time and reason. Repeated URLs replace earlier entries. Failed or
truncated reads yield no nomination. An off-assignment URL requires review
and never enters a check baseline. A rejected URL remains ineligible.
The owner records rejection in settings. Acceptance requires a new explicit
source set and fresh schedule.

In the fixed-source mode an exact key and quote must occur under at least two
owner-assigned publisher IDs. Conflicting quotes are withheld. One hostname
cannot carry different publisher IDs. The owner must group aliases, syndication
and related sites. Agreement is evidence of matching text. It cannot establish
that two investigations were independent or that a statement is true.

Use conservative timestamps from the start of the survey. A deferral preserves
the evidence age. Require a successful previous cycle, complete approved page
set, consecutive attempt, matching digests and enough remaining validity for
another interval. Disable checks for open discovery. Keep only the last
successful fact baseline for comparison. Missing, disputed or expired evidence
and synthesis failures are explicit unsuccessful outcomes.

## Consequences

Exact matching sacrifices recall for a reproducible rule. A semantic similarity
score or a model vote cannot grant access. The owner should compare the false
positive rate and incremental information on labeled samples before considering
any automated promotion. The first trial is too small to support that change.
