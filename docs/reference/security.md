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

Repository-owned Nuo assets live under `.nuo/`, the shared skill directory `.agents/skills/` and root instruction files `AGENTS.md`, `.cursorrules` and `.windsurfrules`.

| Path | Trust Domain | Purpose |
| :--- | :--- | :--- |
| `.nuo/config.toml` | Per-table projection (`[mcp]`, `[[hooks]]`, `[workspace]`) | Shared project configuration tables |
| `.nuo/mcp.json` | `Mcp` | Project MCP servers (`mcpServers` JSON, stdio `command` or Streamable HTTP `url`) |
| `.nuo/skills/`, `.agents/skills/` | `Skills` | Project skills (`<name>/SKILL.md`) |
| `.nuo/instructions/` | `Instructions` | Scoped project instructions (`*.md`) |
| `.nuo/hooks/` | `Hooks` | Project lifecycle hooks |

## Skill installation

The owner selects an installation scope on the server. Each directory holds
a real `<name>/SKILL.md` and the reviewed companion files.

| Scope | Root | Extra field |
| --- | --- | --- |
| `user` | Server data directory under `skills/` | |
| `shared_user` | `~/.agents/skills/`, or `$NUO_HOME/.agents/skills/` in an isolated instance | |
| `role` | Server data directory under `roles/<role>/skills/` | `role` |
| `project` | `<project>/.nuo/skills/` | Absolute `project` |
| `shared_project` | `<project>/.agents/skills/` | Absolute `project` |

Both project directories contribute to the same Skills trust digest. A
new or changed project skill needs workspace review. Installing a skill
never grants tool permissions. Other clients that read shared directories
apply their own policies. Within the user and project scopes, a Nuo-specific
skill shadows a shared skill of the same name. From highest to lowest
precedence, the scopes are project, configured paths, role, user and remote.

The server records file ownership under `skill-receipts/` in its state
directory. It accepts up to 256 regular files and 64 MiB per skill, including
a UTF-8 `SKILL.md` of at most 1 MiB. It rejects links, hidden paths, nested
skill manifests and empty directories. It installs files without executable
bits. Review scripts separately before invoking them.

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
