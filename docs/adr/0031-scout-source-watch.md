# ADR-0031 · Deferring fixed-source patrols

Proposed 2026-12-25. Extends [ADR-0021](0021-scout-patrols.md)
and [ADR-0024](0024-scout-citations.md).

## Context

The [strategy trial](../dev/internals/scout-strategy-trial-2026-12-25.md)
published three distinct survey findings and eight repeats were correctly
suppressed. The repeated surveys still used model requests. A separate
report failure also left a verified finding without a readable report.

A recurring owner may know every page that matters to a survey. Open
research, a changing roster or incoming discoveries can depend on much more
than a list of URLs. A change detector must preserve that distinction.

## Proposed decision

Allow an explicit fixed roster with one declared public HTTPS page per
survey domain. Keep this policy in the existing team contract and ledger.
A role grant alone never triggers a fetch. The Server owns the schedule,
the Agent owns admission and observations from actual tool execution, and
the Web plugin owns retrieval, address checks and content extraction.

* During each model survey, collect a digest only for a successful,
  single, canonical Markdown read of that exact page. Use a typed, complete
  Web article. Include the requested URL, reader, title and returned text.
  A citation, model output or separate sampling request cannot seed the
  baseline. Persist at most eight page digests in the current team row.
* At an eligible deadline, first commit a checking state. Obtain a fresh
  read through the same parent, role and tool permission path for each
  registered page, under scheduler and child slots. No model is invoked.
  Hold no owner ballot lock across Web I/O. Re-evaluate pending work and
  challenges under the ballot boundary before committing a deferral.
* Only an entirely unchanged set can defer a clean, successful wave.
  Preserve the booked cycle deadline for deterministic replay and use
  the next base clock slot for the check. Never defer through evidence
  expiry. An owner cap of 1–24 consecutive deferrals forces a full wave.
  The forced wave, first wave and known mandatory work skip comparison.
  A lost check goes directly to a full wave on recovery. Commit the new
  baseline state together with the first survey claim.
* Preserve attempts, reports, ballots, evidence age, alerts and change
  subscriptions while deferring. Expose check and deferral counters
  separately. These Web calls can incur reader charges. Existing inference
  thresholds apply to model requests.
* If synthesis fails, preserve the failed outcome and a separate bounded
  receipt of accepted evidence at settlement. Keep that receipt out of
  subsequent prompts and downstream updates. Retain it on the same
  ten-cycle horizon as the original report. Older archived failures may
  have no recoverable evidence.

## Alternatives and consequences

A timer alone has no signal about source changes. Trusting model-declared
URLs would let unobserved claims suspend future checks. Fetching a baseline
before the survey adds requests and can sample a different page. Replaying
cached survey conclusions as fresh evidence would distort review ages,
domain quality and votes. A separate polling service would duplicate
admission, revocation and recovery.

Comparing the rendered page can trigger extra surveys on incidental
changes. Reader-side omissions, stale caches and changes between samples
can hide updates. A bounded full refresh limits reliance on the detector.
The [operator guide](../how-to/scout-watch.md) describes the limits and
the [tests](../../src/schedules/team/tests/watch.rs) cover the ledger.
