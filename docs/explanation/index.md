# Explanation

Discursive documentation that explains how and why Nuo is built the way it is.

| Article | Explains |
| :--- | :--- |
| [Architecture Overview](architecture-overview.md) | Server, library, and client boundaries and the lifecycle tiers. |
| [Context Engineering](context-engineering.md) | How model context is declared, budgeted, and kept honest. |
| [The Security Model](security-model.md) | Admission vs enforcement, synchronous policy, and trust accounting. |
| [Interrupt Semantics](interrupt-semantics.md) | Round-scoped interrupt behavior and durable interrupt records. |
| [Command Records and Receipts](command-records-and-receipts.md) | Why acts are remembered and readings are ephemeral. |
| [OpenCode Provider Integration](opencode-provider-integration.md) | How OpenCode surfaces are delivered as Provider Plugins. |

For terminal UI design see [`nuo-cli/docs/explanation`](https://github.com/runnuo/nuo-cli/tree/main/docs/explanation).
Architectural decisions live in [nuo-server ADRs](../adr/README.md) and
[shared nuo-lib ADRs](https://github.com/runnuo/nuo-lib/tree/main/docs/adr).
