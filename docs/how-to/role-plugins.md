# Role Plugins

Package a custom agent role as a declarative directory under
`$XDG_CONFIG_HOME/nuo-server/roles/<id>/`: identity, the Tool Plugin packages it
depends on, the tool names it selects, and its permission posture. A role
carries no executable code and no MCP server configuration.

---

## 1. Package Layout

Each Role Plugin is a self-contained directory whose name is a strict kebab-case
`id` (for example `security-auditor`):

```text
~/.config/nuo-server/roles/security-auditor/
├── role.toml          # Required manifest (schema_version = 4, closed)
├── prompt.md          # Optional identity prompt referenced by `prompt_file`
└── wordmark.txt       # Optional TUI asset referenced by `entry.tui.wordmark_file`
```

- `/role` management verbs (`approve`, `revoke`, `list`, `inspect`) are reserved
  and cannot be used as role ids. Domain roles such as `philosophist` and
  `operator` are installed as regular Role Plugins.
- All relative asset paths (`prompt_file`, `entry.tui.wordmark_file`) are
  validated lexically and canonically to stay strictly inside the package
  directory (symlinks escaping the directory are rejected).
- Unknown keys are rejected. Removed fields such as `[[capabilities.wasm]]`,
  `capabilities.admit_mcp`, and bundled `[mcp.*]` tables are parse errors.

---

## 2. Manifest Format (`role.toml`)

```toml
schema_version = 4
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

# Optional presentation metadata.
[entry]
tagline = "Security review in your repository"
accent = "focus"

[entry.tui]
wordmark_file = "wordmark.txt"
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
admitted package changes (`role.toml`, `prompt_file`, or the wordmark), its
SHA-256 digest shifts and Nuo fails closed (`changed`) until you run
`/role approve <id>` again.
