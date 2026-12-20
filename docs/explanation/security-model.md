# The Security Model

Nuo separates **admission** (may this content enter the workspace/session?) from
**enforcement** (may this act execute?) and records trust grants in server storage. The execution host decides tool authorization synchronously after mandatory gates.

## Two Phases

- **Admission** — workspace assets (instructions, skills, MCP config, hooks, role
  and provider packages) are fingerprinted and admitted by content digest. A
  changed digest fails closed until re-approved.
- **Enforcement** — every tool invocation is evaluated by pure policy gates:
  confinement, declared file access, shell policy, risk profile, and human
  approval requirements.

## One Decision Vocabulary

`nuo-protocol` defines the wire-visible vocabulary (`TrustDomain`,
`WorkspaceTrustState`, `WorkspaceSecuritySnapshot`, permission requests and
decisions). `nuo-persistence` stores grants and projects current state;
`nuo-authorization` applies mandatory gates and consults the host policy in `composition/kernel_host.rs`; `nuo-agent` asks for decisions before
executing a tool.

## Invariants

- A declaration must be enforced: capability declarations without a gate or test
  are removed.
- Policy crates do not perform I/O and do not open storage.
- Secrets never enter workspace configuration; they live in environment variables
  or owner-only credential files.
- Provider Plugin WASM hooks run in a bounded `wasmi` sandbox with explicit host
  capabilities; native Tool Plugins run as admitted stdio processes whose
  policy descriptors are validated against their implementations at startup.

## Reference

- [Security Reference](../reference/security.md)
- [Architecture Overview](architecture-overview.md)
