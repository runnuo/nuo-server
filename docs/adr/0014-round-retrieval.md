---
id: ADR-0014
title: "Thread-scoped retrieval and ephemeral evidence"
status: accepted
date: 2026-12-24
scope: [nuo-server, nuo-plugin-host, nuo-persistence, nuo-agent]
---

# 0014. Thread-scoped retrieval and ephemeral evidence

Implements the local contract of nuo-lib ADR-0029. The original memory tool accepted a role name from the model and defaulted to a particular role. Tool presence also implicitly enabled writes. Both choices conflicted with thread restoration and scope isolation.

## Ownership

- Persistence reads the thread id, workspace and frozen role declaration together. The server derives the memory key. Role keys retain the previous role id. Session and project keys include the role and a digest of the thread id or bound root bytes. Missing bindings fail closed. Existing role-wide records cannot be safely reassigned to projects.
- Automatic retrieval and turn writes are independent. A fresh visible prompt that passes admission may trigger either. The original user text is captured before hooks add context. Hidden inputs and explicit retry rounds skip both. Ordinary provider retries reuse the same material. A completed exchange uses the write key resolved at admission. Passive reads never reinforce memory. Explicit reads can reinforce when writes are enabled.
- The plugin host identifies eligible readers at mount. The server intersects package-qualified identity, exact role capability, active tool instance, availability, deny rules and descriptor eligibility. Calls reuse the broker's package admission check. Native admission remains a trust decision. A local declaration cannot sandbox arbitrary native code. Only install reviewed packages.
- The agent projects evidence as hidden user data immediately before the latest visible user message. A task-local binding scoped to the owning agent covers assembly, retry projections and the blocking estimate. It expires before finalization. Persisted messages, the instruction prefix and the memory input exclude the injected block. Model answers can quote evidence and request diagnostics may contain provider input. Treat both as sensitive.

## Scheduling and failure

Sources run concurrently under one deadline. The host preserves completed batches when another source fails or times out. Cancellation drops pending futures. A running SQLite read may finish on the blocking pool. The time budget bounds waiting for sources, excluding subsequent rendering and model work. Logs identify failures without logging the query.

One item per source per pass preserves rank and declaration order. Different engines' scores have no shared calibration. Exact trimmed duplicates keep the first citation. A global result cap and the shared token estimator bound the rendered block including provenance. Oversized excerpts shrink with a truncation flag. Very small budgets may yield no evidence. The estimator can differ from a provider's tokenizer.

## Decisions deferred

Keep indexing, embedding models, reranking and graph traversal inside the corpus package. Add per-source overrides or learned fusion only with retrieval evaluations demonstrating starvation or poor ranking. The initial small corpus uses deterministic bilingual keyword matching and returns whole passages, so a second read tool would return the same bytes. Web tools remain available for explicit research. A network search must never silently receive each prompt.
