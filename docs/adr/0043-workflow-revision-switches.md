# ADR-0043 Checked workflow revision switches

Accepted 2026-12-25

## Context

A schedule owns the event cursor, usage, history and committed workflow
state. An extension release can change every internal agent ID even when
its logical members stay the same. Editing only a digest can leave an
unusable plan. Reusing an action name for another operation can also
change an existing remote grant.

## Decision

Keep a single source of intent in server.toml. The local owner supplies
both immutable workflow digests and pauses the plan. Preview and apply
verify both packages, workflow and parent identity, orchestration strategy,
state version, internal member names, declared agents, spawn grants,
change support and the operation behind every shared action. Probe the
candidate's first decision with the last committed state. Discard the
result after checking it with the same admission rules as normal dispatch.

Apply holds the daemon lease and the configuration writer lock. Replace
only the selected digest and corresponding internal agent IDs. Check the
parsed result against the intended schedules and grants and publish it
atomically. Keep the schedule paused. Never grant an agent, emit an event,
rewrite a checkpoint or mutate retained reports as part of this command.

Until a new commit, a primary agent ID change requires two verified
workflow manifests mapping the same logical member in the same parent
extension. A commit records the new primary and digest together. The
previous revision must remain installed through this transition.

## Consequences

Rollback follows the same path with the digests reversed. It preserves
new evidence, consumed events, costs and failures. If the old code rejects
current state, rollback fails closed. Incompatible state versions need a
fresh plan and a migration defined by the plugin author. The host cannot
infer a safe conversion from arbitrary JSON.

The owner schedules a maintenance window for apply. This avoids racing
daemon admission, package removal and runtime configuration writes.
Preview does not stop a daemon. The probe makes no model or network call
and cannot predict later task results or simulate live upstream changes.
