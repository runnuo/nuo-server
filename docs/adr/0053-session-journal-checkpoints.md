---
id: ADR-0053
title: "Recoverable checkpoints for all session journal records"
status: draft
date: 2026-12-29
scope: [nuo-persistence, workspace-effects, daemon]
superseded_by: null
negative_knowledge: true
---

# 0053. Recoverable checkpoints for all session journal records

Proposed on 2026-12-29. Implemented locally, pending maintainer review.

## Context and Problem Statement

A dialogue snapshot used to omit workspace effects. One small edit in a
segment could permanently retain tens of megabytes of superseded dialogue.
Segment rotation alone limited individual files. Idle sessions never reached
another checkpoint and retained their entire tail.

## Architectural Decisions

Keep one ordered journal per session. The checkpoint owns both the thread
state and a separate collection of workspace effects at one sequence.
Effects retain their identifiers, observation order, completion, reversal
and expiry. A transcript replacement leaves this collection intact.
The checkpoint also carries the effect allocator watermark and latest
operation receipt. A checksum covers the encoded checkpoint and its sequence.

1. Under the session append gate, seal a durable prefix and move subsequent
   appends to a successor. Allow one checkpoint job per session. Replay the
   sealed input outside the append gate. Use the journal as the input even
   when a caller holds a live, possibly speculative, thread object.
2. Check identity, frame integrity and continuity. A legacy bare thread
   snapshot covers dialogue alone. Fold workspace effects from all retained
   segments, including those before its sequence. A modern checkpoint covers
   both, so leftover covered files are safe to ignore after a crash.
3. Stage, sync and read back the checkpoint. Under the layout lock, check
   deletion, publish by rename and sync the directory on Unix. Only then
   reclaim superseded inputs. A failed read or publication leaves the inputs
   available. A cold open can trim an incomplete final append or a final
   payload with an invalid checksum. Interior corruption, invalid headers
   and unreadable checkpoints fail recovery.
4. Normal appends schedule work after 512 frames or 64 MiB of pending
   records, whichever comes first. These are scheduling thresholds.
   The daemon scans for old multi-segment or covered journals after readiness.
   Daily maintenance and offline compaction also seal small pending tails.
5. Expire completed pre-images by journaling the selected effect IDs before
   changing the shard. Retain the evidence. Restore effects before publishing
   the transcript watermark. A failed catch-up blocks blob collection.
   A journal with effects alone needs only the shard watermark. When
   rebuilding a store, process root sessions individually and retain child
   identities for parent-first replay.

Catalog version 15 fences older writers before the server or offline command
can publish the new format. Older implementations can truncate unknown frame
kinds and skip unfamiliar checkpoints. Upgrade is forward-only. The gate
depends on keeping the catalog with its journals.

## Consequences & Trade-offs

Reclaimable bytes no longer depend on which segment contains a workspace
event. Storage still grows with actual retained history. A checkpoint needs
temporary space for one additional encoded session and CPU to replay and
validate it. Initial migration reads historical files and can be slow.
One damaged session is reported separately and prevents rolling journal
backup replacement. Successful sessions remain usable.

Tests exercise legacy mixed segments, concurrent appends, missing or damaged
input, interrupted cleanup, effect ID allocation, projection rebuild, expiry,
repeated compaction and the incompatible-writer gate.

## Discarded Alternatives

* Deleting old files by size or age can discard the only surviving undo
  evidence or an acknowledged turn. Retention is a user decision at thread
  granularity. Monitoring reports logical bytes separately from reclamation.
* A separate effect log needs a second durability boundary and a protocol to
  coordinate checkpoints, deletion and backup across streams.
* Treating the content shard as the sole effect store defeats shard rebuild.
* Compressing segments leaves replay, repeated serialization and indefinitely
  pinned records in place.

## Links

[Attempt accounting](0052-incremental-attempt-accounting.md) ·
[Backup generations](0054-journal-backup-generations.md) ·
[Operator guide](../how-to/session-storage.md)
