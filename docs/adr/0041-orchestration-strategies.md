# ADR-0041 · Hosted orchestration strategies

Accepted 2026-12-25. Extends [ADR-0040](0040-hosted-orchestration.md).

## Context

The default ReAct loop decides how an individual agent works. An owner
may also want multiple agents to act in a known order or independently.
Neither case requires an additional scheduler, provider client, or
persistent agent with its own conversation history.

## Decision

A revision declares its strategy and ordered agent definitions. The
loader selects either a sandboxed WASM guest or a host implementation
of a fixed strategy. Both consume the same bounded Event and propose one
Action at a time. The schedule worker validates that action, accounts for
usage and handles cancellation, evidence, persistence and publication.
The existing SpawnRuntime remains responsible for delegated execution.
It checks live parent capabilities and the canonical adapter grant again
after waiting for a slot. Installing a strategy never enables spawn.

Pipeline passes the previous answer to the next agent. Parallel requests
one ordered batch. Only use pipeline if every recipient may read the
preceding result. Parallelism depends on free slots and budget policy.
Use WASM for domain-specific validation, branching or change inputs.
A native manifest cannot carry executable bytes.

## Boundaries

The decisions available today are run, batch, direct read and commit.
A guest cannot mint communication rights, modify the peer directory,
claim work on behalf of an arbitrary participant or bypass the parent
session. ACP remains the peer communication contract. Peer messaging
or autonomous swarm membership would need explicit authorization,
revocation and delivery rules before exposing new guest operations.

Keep host policies together in nuo-plugin-host while keeping durable
schedule execution in `src/schedules/` and schedule-independent single-cycle
execution (`WorkflowRunner` / `run_workflow`) in `src/workflows/`
([ADR-0048](0048-decoupled-workflow-runner-and-plugin-governance.md)). Both
consumers share the exact same bounded `Event`/`Action` contract, action
validation, `StructuredReport` host attestation, and `SpawnRuntime` admission
boundary. Tool discovery indexes local manifests separately from execution
admission.
