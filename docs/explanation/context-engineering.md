# Context Engineering

How the model's context is declared, measured, and kept honest.

The normative vocabulary lives in `nuo-protocol`; assembly and compaction live in
`nuo-context` in `nuo-agent`. The inspector projects the same plan over Wire so clients never
recompute it.

## Core Rule

Every context element names its moment, topic, rank, stability, and budget.
`Policy::compile` rejects incomplete or duplicate declarations at construction.

## Lifecycles

| Moment | When | Lossy | Effect |
| :--- | :--- | :--- | :--- |
| **Assemble** | every model request | never | pure projection of declared inputs |
| **Admit** | before a round | never | appends a durable fact |
| **Relieve** | between turns | yes, with notice | persists a projection checkpoint |
| **Evict** | mid-round | yes, preserving uncommitted tail | checkpoint |
| **Resume** | hydrate / branch switch | rebuilds projections | restores baseline |

## Where New Context Goes

- Standing rule for every request: declare a context source with a `Topic`, a
  budget, and an overflow strategy; prefer scoped instructions when user-editable.
- Per-role/provider/model rule: `.nuo/instructions/*.md` or user instruction
  selectors, not a new source.
- Request-local data: a message with explicit provenance, not a second global
  instruction channel.
- Shrinking old output: request projection / compaction policy, never rewriting
  durable facts.

## Ownership Boundaries

- **Vocabulary**: `nuo-protocol` (`ContextPlan`, `Topic`, `InputKey`, budgets).
- **Assembly & compaction**: `nuo-context` in `nuo-agent`.
- **Inspection**: `/context` and `QueryContextPlan` project the server's computed
  plan; clients render it without re-deriving thresholds.

## Related

- [Architecture Overview](architecture-overview.md)
- [Interrupt Semantics](interrupt-semantics.md)
- Shared ADRs in [`nuo-lib/docs/adr`](https://github.com/runnuo/nuo-lib/tree/main/docs/adr)
