# ADR-0016 · Creation grants, live links and cooperative work

Accepted 2026-12-24

## Context

Creating a supervised child and consulting a running session have different
lifetimes and costs. An installed role can staff many agents. Its name cannot
identify a particular recipient. The former tool enum could not describe
admitted packages. Listing peers without serving their mailboxes left
delegations pending.

## Decision

Keep the shared identity and task templates in `nuo-protocol`, and child
execution in `nuo-agent`. The Server composition root constructs a finite
catalog from the server owner's configuration and the existing plugin
admission ledger. Absent grants preserve the three public presets for
callers whose active tool selection allows spawning. Explicit grants
replace the set. The empty set removes the adapter. Catalog construction
never substitutes developer for an unresolved role.

Use three independent contracts.

| Contract | Owner | Invariant |
| --- | --- | --- |
| Instance lifetime | Spawn runtime, session driver and job manager | The creator holds the child handle. Background work belongs to its host job. Contacting a peer creates no ownership. |
| Delivery | ACP address, mailbox, envelope and Fabric | Replies match the expected peer and request. Cancelled or timed-out waiters release subscriptions. An old mailbox cannot send as a replacement session. |
| Authority | Host-selected RoutingPolicy and session registration | The host supplies membership and canonical workspace. Discovery, message delivery and channel operations each require authority. A link grants no transcript, file, spawn or supervision rights. |

The configuration graph grants directed delegation and group membership.
A group grants mutual delegation and its own board. Overlapping groups
remain separate. Explicit host policy may grant other intents. The trusted
host owns routing primitives. Model-facing adapters use restricted entry
points. A connector named ACP cannot publish host tools. The Server
includes collaboration in its normal build. Empty links and groups grant
no peer tools and start no consultation workers.

A receiving session answers using one isolated, tool-free provider call,
with its role and the supplied task. It checks the receiving route's spend
policy and records priced usage when available. Revoking a source cancels
its in-flight consultation and blocks old queued work. Timeouts bound the
wait. Cancellation cannot undo a provider request already sent.
A channel notification creates a notice and never injects a new user turn.

## Composition and trade-offs

Use directed edges for a hierarchy of requests, hubs and direct peers.
Use groups for a mesh, pub/sub and a shared blackboard. Atomic claims
let independent workers choose tasks.

> **Update ([ADR-0048](0048-decoupled-workflow-runner-and-plugin-governance.md)):**
> The former `src/coordination.rs` module (`coordinate_peers` — `pipeline` and
> `contract_net`) was retired in favor of the standalone `workflows` capability
> (`run_workflow`), keeping ACP strictly focused on live session consultation
> and group boards.

A tool plugin cannot safely own the host's execution limits or ledger.
A second identity registry, a topology enum per organization and a
separate daemon all introduce additional state to reconcile. Keep ACP
and workflows as Server modules with dependency checks. Extract a
crate when another host needs to run the same routing or workflow
implementation. No external transport or plugin ABI change is required.

The standard deployment is one Server process. Board state is bounded
and volatile. Consultation does not confer shared memory or recursive
execution. [ADR-0017](0017-durable-schedules.md) defines persistent
scheduling for child tasks. Distributed ownership and durable board
queues remain separate concerns.

## Verification

Run the [collaboration examples](../how-to/agent-collaboration.md) with
a disposable configuration. The ACP tests exercise revocation, queue
pressure, stale handles, competing claims and group boundaries. Hosted
tests cover grant changes, isolation and budget refusals. Coordination
tests check rejection, missing edges, invalid bids and a single winner.
The headless suite checks tool schemas, actual child execution and the
disabled catalog through CLI and Server processes.
