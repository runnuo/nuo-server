# Security Reference

Exact surface map for Nuo's admission-and-enforcement model. Shared tool
policy lives in `nuo-agent/crates/nuo-authorization`; wire vocabulary lives in
`nuo-lib/crates/nuo-protocol/src/security.rs`.

## Ownership Map

| Surface | Owner |
| :--- | :--- |
| `TrustDomain`, `WorkspaceTrustState`, `WorkspaceSecuritySnapshot` | `nuo-protocol::security` |
| `resolve_contained` path authority | `nuo-protocol::execution` |
| Synchronous tool gates, shell rules, flow sanitizers | `nuo-authorization` |
| Round guards and human channels | `nuo_agent::runtime` |
| Final server tool authorization | `nuo_server::composition::kernel_host` |
| Workspace inventory | `nuo_server::security::inventory` |
| Trust grant ledger and durable role snapshots | `nuo-persistence` |
| Digest comparison, denial and lease expiry | `nuo-trust` |
| Workspace decisions and additional directory access | `nuo_server::security::workspace` and `nuo_server::workspace::roots` |
| Provider WASM sandbox with fuel/memory caps and explicit host imports | `nuo_plugin_host::wasm` |
| Inter-agent crossing / envelope boundary enforcement | `nuo_server::acp` |
| Plugin package lifecycle and admission orchestration | `nuo_plugin_host` |

## Project Workspace Layout (`.nuo/`)

All repository-owned Nuo assets live under `.nuo/` (plus root instruction files `AGENTS.md`, `.cursorrules`, `.windsurfrules`). `.agents/` is deliberately not read.

| Path | Trust Domain | Purpose |
| :--- | :--- | :--- |
| `.nuo/config.toml` | Per-table projection (`[mcp]`, `[[hooks]]`, `[workspace]`) | Shared project configuration tables |
| `.nuo/mcp.json` | `Mcp` | Project MCP servers (`mcpServers` JSON, stdio `command` or Streamable HTTP `url`) |
| `.nuo/skills/` | `Skills` | Project skills (`<name>/SKILL.md`) |
| `.nuo/instructions/` | `Instructions` | Scoped project instructions (`*.md`) |
| `.nuo/hooks/` | `Hooks` | Project lifecycle hooks |

## Trust Ledger

`nuo-persistence` stores workspace trust grants keyed by workspace/domain and
content digest. An asset is trusted only while its current digest matches; a
changed digest fails closed as `Changed` until re-approved. New approvals last 30 days and expire at the exact deadline. Denials have no lease and apply to the recorded digest. Admission is checked
for authored workspace content (instructions, skills, MCP config, hooks) and for
code-carrying or elevating plugins (Provider, Tool, Role).

## Enforcement Gates

- **Confinement**: workspace file access is resolved through the single path
  authority; tools declaring file access are path-bound automatically.
- **Permissions**: tool risk profile, declared accesses, shell policy, and human
  approval requirements produce Allow / Confirm / Deny decisions.
- **Autonomy**: when no interactive client is attached, questions follow the
  configured autonomous fallback policy and every policy settlement is labeled;
  permission and stdin requests fail closed.
- **WASM**: Provider Plugin modules run without ambient WASI, with deterministic
  fuel and bounded memory; host imports (`env_get`, `http_request`, state, log,
  time, randomness) are individually permission-gated and HTTP egress is
  SSRF-checked. Native Tool Plugins are separate admitted processes whose
  descriptors declare risk, scope rules, and readiness/timeout policy.
- **Secrets**: API keys and OAuth tokens live in owner-only credential stores or
  environment variables, never in workspace configuration.

## MCP admission

Each connector uses the trust store supplied by its session. Project connectors require current MCP workspace trust. Host-wide connectors require a matching user asset grant for the current command or endpoint and its environment. A missing decision, changed asset or failed check prevents connection and drops any cached transport.

## Verification

Run the locked workspace suites in `nuo-agent` for authorization and agent execution, in `nuo-server` for ledger isolation, connector reuse and service integration, and in `nuo-desktop` for local policy.
