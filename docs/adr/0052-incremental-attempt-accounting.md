---
id: ADR-0052
title: "Incremental persistence of request attempts"
status: draft
date: 2026-12-29
scope: [nuo-persistence, agent-accounting]
superseded_by: null
negative_knowledge: true
---

# 0052. Incremental persistence of request attempts

Proposed on 2026-12-29. Implemented locally, pending maintainer review.

## Context and Problem Statement

A model request starts before its containing turn finishes. The agent reports
dirty attempts asynchronously so a crash can leave evidence of an unfinished
request. Treating that set as a wholesale replacement lost earlier keys and
appended an entire transcript per request. At a constant message size the
cumulative bytes grew quadratically with the turn count.

## Architectural Decisions

The agent owns observations. The session owns validation, ordering and the
durable merge. Each attempt is keyed by session, actor, round, turn and
attempt. A missing key in an update leaves that attempt alone. The catalog
and session use the same rules for duplicates, late in-flight updates and
conflicting provider-reported counts. Validate the batch before mutating
the transcript. Hold the session commit gate through append or rollback.

* A standalone update to an established dialogue appends a Usage frame
  (kind 7) containing only the changed attempts. No change means no write.
  An initial metadata frame can establish the thread before its first message.
* A turn appends its attempt changes in the same frame as the turn. A journal
  acknowledgement still precedes the asynchronous SQLite projection.
* Incremental dialogue frames carry only a new or retried round summary.
  Replay merges summaries by round, including older arrays containing
  multiple rounds. Full frames replace the summary history.
* The in-memory index and rollback data are transient. Checkpoints serialize
  attempts in insertion order. Recovery merges attempts even across old
  full rewrites that contained only a dirty subset. For a legacy snapshot,
  use older surviving segments only to fill missing terminal attempts.
  Gaps from earlier pruning make older in-flight records ambiguous.
  Facts absent from every surviving input cannot be reconstructed.
* Full writes remain appropriate for replacing a transcript or branch.
  Replacing dialogue cannot roll billing history back to an older branch.

## Consequences & Trade-offs

Standalone journal cost follows the changed records, independent of transcript
length. Memory includes a key index per loaded ledger. The extra frame kind
requires a writer compatibility gate, shared with the
[checkpoint format](0053-session-journal-checkpoints.md).
The persistence tests measure exact encoded size and cover failed appends,
out-of-order callbacks, legacy replay, checkpointing and reopening.

## Discarded Alternatives

* Dropping in-flight writes makes interrupted requests invisible after a crash.
* A metadata-only save for every attempt still serializes unrelated prompts
  and working state. The initial identity seed is the exception.
* A separate accounting database introduces a second commit boundary for
  completed turns. A compact journal record uses the existing ordering,
  recovery and durability machinery.
