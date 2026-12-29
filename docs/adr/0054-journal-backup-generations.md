---
id: ADR-0054
title: "Independent rolling journal backups with verified file reuse"
status: draft
date: 2026-12-29
scope: [nuo-persistence, backups]
superseded_by: null
negative_knowledge: true
---

# 0054. Independent rolling journal backups with verified file reuse

Proposed on 2026-12-29. Implemented locally, pending maintainer review.

## Context and Problem Statement

Seven daily generations could copy seven complete journal trees on a
filesystem without transparent sharing. A live segment may still grow,
and a checkpoint may replace the files being copied.

## Architectural Decisions

The backup manager publishes complete directory trees. Consistency is per
session. Capture file identities and segment lengths under the session gate,
pin the latest checkpoint, release the gate before copying and retry a
disappearing input. A terminal marker takes precedence over leftover files.
The journal, catalog and external blob store have separate lifecycles.

Published generations may hard-link byte-identical files to the preceding
isolated generation. The first generation after upgrade takes an independent
copy because legacy backups could link to live files. Changed files and
filesystems without hard links use independent copies. A restored live tree
must also be an independent copy.

One lease protects staging, publication and pruning. Sync the staged files
and publish by rename before retiring any previous generation. Directory
sync is used on Unix. Remove interrupted staging trees under the same lease.
The daemon keeps the newest seven published journal generations. A missing
or empty tree does not consume a generation.

## Consequences & Trade-offs

An unchanged tree still costs a comparison pass. Hard-linked backups share
the risk of damage to a common inode. Local generations are recovery points
for journal records. Independent disaster recovery requires a separate copy
of the entire instance, including referenced blobs. Logical file sizes can
substantially exceed unique physical use.

Tests cover independent live files, verified reuse, fallback copying, restore
and append, stale staging cleanup, publication failure and pruning.

## Discarded Alternatives

* Hard-linking live segments lets later appends change earlier generations.
* Trusting filenames, timestamps or lengths misses equal-size replacement
  and corruption.
* A chain of incremental deltas makes recovery depend on earlier generations
  and complicates pruning. Complete trees preserve simple copy-based restore.
* Requiring filesystem-specific cloning would make the guarantee vary by host.

## Links

[Session checkpoint protocol](0053-session-journal-checkpoints.md) ·
[Operator guide](../how-to/session-storage.md)
