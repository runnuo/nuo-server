---
id: ADR-0015
title: "Personal memory and role storage"
status: accepted
date: 2026-12-24
scope: [nuo-server, nuo-persistence, nuo-agent, nuo-host, nuo-protocol]
---

# 0015. Personal memory and role storage

[ADR-0014](0014-round-retrieval.md) covers round admission and transient evidence. A personal preference must survive a change of subject. A corrected statement must also stop appearing in ranked results. Searching a transcript alone fails both requirements.

## Ownership and boundaries

The server owns personal memory. The role selects a scope, write mode and optional profile in its frozen declaration. Its prompt explains how to use evidence. Tool packages keep ownership of their own subject indexes. A corpus reader receives the current query only. It has no automatic route to the profile, memory store or cache. The agent projects material into the current model request and reports the completed exchange against the original scope. No executable role, plugin-specific database driver or new network service is needed.

The user boundary is one local server data root. Sharing that root shares personal memory. A multi-user service would require an authenticated user dimension before enabling this feature. A role name identifies a persistent namespace even across upgrades and reinstallation. Directory separation does not sandbox native code with the same OS privileges.

Use the server's resolved [XDG directories](https://specifications.freedesktop.org/basedir/latest/) including application and instance overrides.

| Relative to | Path | Lifecycle |
| --- | --- | --- |
| Config | `roles/<id>/` | Installed declaration, prompt and assets |
| Data | `roles/<id>/memory.db` | SQLite profile and archive, covered by rolling backups |
| Data | `models/potion-128m-v1.bin` | Optional shared read-only model weights |
| Cache | `roles/<id>/potion-v1-<scope digest>.vec` | Regenerable private embeddings and IDs |

Opening a role lazily copies its exact and delimited keys from the legacy database. The import marker commits with the copy. Keep the legacy file for rollback. Stop the old writer before upgrading. Never run both versions as concurrent writers. Removing the new database also removes the marker and can restore old records on the next open.

## Selection and correction

1. Read the enabled profile on fresh admitted questions independently of automatic search. Pinned instructions have user priority. Facts are data. Current user input takes precedence. Each explicit category has eight slots of up to 180 UTF-8 bytes each. Keys share one namespace. Profile overhead is separate from the passage budget.
2. On successful turn writes, recognize a small set of short Chinese and English self-descriptions. Keep one provisional value per field with source ID and a 30, 90 or 180 day lifetime. Archive insertion, replacement and retirement of previous linked exchanges are atomic. Explicit settings override observations. Ordinary questions, assistant answers and retrieved passages cannot directly set instructions. Pattern matching can misclassify text. There is no automatic inference of a biography or sensitive traits.
3. Search visible exchanges using full text, Han pairs and optional local cosine similarity, followed by salience and decay. Authority stays in SQLite. Every candidate and context read checks scope, expiry and retirement. Only live IDs participate even if a stale cache survives. Complete turns remain available through `recall_memory` with `context:<id>`, plus at most one visible exchange on each side in that thread. Automatic excerpts mark truncation. The agent can query again or consult the independent reading corpus.
4. Forget removes the slot and its linked exchanges, then invalidates the scope cache. Clear removes all archive and profile rows in that scope. Neither operation redacts independent mentions, thread history, backups, the legacy file, already constructed prompts or provider records. Expiration suppresses retrieval and does not promise physical deletion. Ongoing turns can write again. Avoid secrets in conversation.

## Alternatives and costs

A single global database simplifies migrations but couples role backup and removal. A store per thread prevents intentional continuity. One database per role with scoped rows preserves both continuity and finer boundaries. Plain text instructions inside the package mix private preferences with distributable content. Model-written summaries add inference cost and make incorrect conclusions difficult to trace. Explicit commands plus expiring sourced observations trade coverage for predictable updates.

At the current 1,000-exchange limit a local scan needs no approximate index service. The optional [multilingual static model](https://huggingface.co/minishlab/potion-multilingual-128M) uses a pinned int8 conversion, simplified unigram segmentation, normalized 256-dimensional sums and the first 512 characters of each user prompt. The 0.32 cosine floor is a heuristic. Scores are retrieval signals, never probabilities or proof. Exact names and assistant text remain searchable lexically. Cold load, invalid weights and contention can fall back to lexical search. A cold cache rebuild may exceed the automatic deadline. The server never downloads a model during chat. Revisit ranking, normalization and index size with multilingual evaluations before scaling the archive.
