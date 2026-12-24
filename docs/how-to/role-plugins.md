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

## 4. Automatic retrieval

Add the package to dependencies, select its reader explicitly and declare the qualified producer. Keep any existing tools needed by the role.

```toml
[dependencies]
tools = ["philosophy-corpus"]

[capabilities]
tools = ["search_philosophy", "recall_memory"]

[memory]
scope = "role"
write = "turn"
strategy = "hybrid"

[retrieval]
auto = true
producers = ["memory", "philosophy-corpus/search_philosophy"]
top_k = 6
budget_tokens = 1600
max_latency_ms = 800
```

The plugin receives the current visible prompt automatically. Only admit trusted local readers. The descriptor must opt in with `retrieval.local.v1`, declare read-only risk, no effects or scope target, always available and safe for speculative use. User input, vision, control flow, child agents and path access are excluded. The package must declare confinement and omit network, execution and filesystem permissions. A missing or failed producer contributes no passages.

Select 1–8 distinct producers. Set top_k to 1–20, budget_tokens to 1–8192 and max_latency_ms to 1–5000. Queries over 16 KiB skip automatic retrieval. The hybrid dialogue strategy combines lexical search, optional local embeddings and memory ranking. Project scope requires a workspace. With write off, history remains readable. To disable dialogue memory set scope to none, turn writes and profiles off and remove the memory producer.

Existing threads retain their saved declaration. After installing a new package, reload plugins and select the role again or start a fresh thread. See [ADR-0014](../adr/0014-round-retrieval.md) for failure and privacy semantics.

## Personal memory

Enable `profile = true` in `[memory]` with a nonempty scope. It defaults to false. Role scope shares the local user's memory across threads in this server instance. Project and session scopes restrict both profile and dialogue. The model provider sees the active profile with each eligible question, even when automatic search is off. Inspect provenance and expiration with `/memory`. The model cannot issue these settings through the recall tool.

```text
/memory pin language 默认用中文
/memory set occupation 软件工程师
/memory
/memory forget occupation
/memory clear confirm
```

A repeated key replaces its previous value. Turn writes also recognize short self-descriptions such as “我正在研究自由意志”. Use the matching slot name to correct an observation. Forget deletes linked exchanges. Clear affects the current memory scope. Conversation history, legacy copies and backups remain separate. See [ADR-0015](../adr/0015-personal-memory.md) for lifecycle and limitations.

### Optional offline semantic search

Run from the server checkout with Python 3.11+, NumPy and the intended instance's environment. This preparation step downloads and verifies the pinned model and tokenizer. Use a persistent download cache if preferred.

```sh
data="$(nuo-server --print-data-path)"
python3 scripts/dev/prepare-memory-model.py "$(mktemp -d)" "$data/models"
```

Restart the server after installation. Check `/memory` after warmup. Without the weights the profile, keyword search and context reads still work. Developers can set `NUO_TEST_MEMORY_MODEL="$data/models/potion-128m-v1.bin"` for the real Chinese recall and cache test.
