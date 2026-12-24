# Role Plugins

Package a custom agent role as a declarative directory under
`$XDG_CONFIG_HOME/nuo-server/roles/<id>/`: identity, the Tool Plugin packages it
depends on, the tool names it selects, and its permission posture. A role
carries no executable code and no MCP server configuration.

---

## Migrate from schema 4

Upgrade the server and the role packages together. Set `schema_version = 5`, remove the entire `[entry]` and `[entry.tui]` tables and omit the wordmark asset. Keep identity in `name`, `description` and the role prompt. The CLI supports local art via `logo.txt` or a CLI plugin's `renderers.wordmark`. A role no longer selects any client settings.

Rebuild the package in a separate directory. Back up any local edits in the installed role before replacing it. From the rebuilt role's source checkout, with the upgraded local daemon running, use the following commands for an existing installation of `developer`.

```sh
nuo-server plugin check dist/developer
nuo-server plugin install dist/developer --force
nuo-server plugin reload role
```

Use the correct ID for each package. Omit `--force` for a first install. An older installed manifest can identify its directory for explicit replacement or removal (`nuo-server plugin uninstall role ID --force`). It cannot be loaded, newly installed or approved. The new manifest has a different digest. Review unconfined roles before approving them again. Thread snapshots use their own format and require no conversion.

## 1. Package Layout

Each Role Plugin is a self-contained directory whose name is a strict kebab-case
`id` (for example `security-auditor`):

```text
~/.config/nuo-server/roles/security-auditor/
├── role.toml          # Required manifest (schema_version = 5, closed)
└── prompt.md          # Optional identity prompt referenced by `prompt_file`
```

- `/role` management verbs (`approve`, `revoke`, `list`, `inspect`) are reserved
  and cannot be used as role ids. Domain roles such as `philosophist` and
  `operator` are installed as regular Role Plugins.
- The relative `prompt_file` path is
  validated lexically and canonically to stay strictly inside the package
  directory (symlinks escaping the directory are rejected).
- Unknown keys are rejected. Removed fields such as `[[capabilities.wasm]]`,
  `capabilities.admit_mcp`, and bundled `[mcp.*]` tables are parse errors.

---

## 2. Manifest Format (`role.toml`)

```toml
schema_version = 5
id = "security-auditor"
name = "Security Auditor"
version = "0.1.0"
description = "Audits codebases for security vulnerabilities"

# Self-identity prompt: use either inline `instructions` or `prompt_file` (not both).
prompt_file = "prompt.md"
# Workspace continuity posture: "bound" (default, project-scoped) or "unbound".
workspace = "bound"

# Tool Plugin packages this role needs installed.
[dependencies]
tools = ["filesystem", "shell", "web", "code-query"]

# The tools this role selects ("*", exact name, or "prefix*").
[capabilities]
tools = ["read", "find_files", "search_text", "todo", "ask_user"]

[permissions]
# Default workspace confinement posture (default: true).
confined = true
# Hard tool deny rules enforced synchronously by nuo-authorization ("tool" or "tool:scope").
deny = ["execute_command", "write_file"]

# Optional declared cognition (executed by the host; no code in the role).
[memory]
scope = "project"          # none | session | project | role
write = "turn"             # off | turn
strategy = "hybrid"

[retrieval]
auto = false
producers = ["memory"]
top_k = 6
budget_tokens = 800
max_latency_ms = 800
```

A role's only elevation is requesting `confined = false`. Code that implements
tools belongs in a Tool Plugin package, never inside a
role.

---

## 3. Using and Approving Role Plugins

- `/role`: list built-in roles and installed Role Plugins (including admission
  status).
- `/role <id>`: hot-swap the active role on the current thread (identity, tool
  selection, deny rules, and confinement posture).
- `/role <id> --new`: start a fresh thread staffed with that role.
- `/role approve <id>`: approve the package's current SHA-256 content digest.
- `/role revoke <id>`: revoke admission and immediately return the active role
  to its confined posture.

Confined roles require no admission approval. Whenever any referenced file in an
admitted package changes (`role.toml` or `prompt_file`), its
SHA-256 digest shifts and Nuo fails closed (`changed`) until you run
`/role approve <id>` again.
