# ADR-0039 · Server actions across CLI and Desktop

Proposed 2026-12-25.

## Context

CLI and Desktop can connect to a local daemon or a remote one. A list
rendered earlier can be stale when a user invokes an action.

## Decision

Use shared binding and invocation types with a closed operation set. Resolve
the digest, plan, action and caller rights again on each call. Reserve
management for owner IPC. An authenticated network caller sees only action
IDs shared by the plan. Return a typed view with a text fallback.

## Consequence

Clients render and submit intent without loading guest code. A shared
server token cannot distinguish individual users. Use separate instances
where participants require different grants. Local in-process Desktop
sessions need a daemon connection to use this contract.
