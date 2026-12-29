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
tools = ["filesystem", "shell", "web"]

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

### Select MCP tools for a role

Give the role the smallest useful set of public tool names. A server that
publishes a tool does not automatically grant a role access to it.

```toml
[capabilities]
tools = ["mcp__handbook__list_resources", "mcp__handbook__read_resource",
         "mcp__handbook__list_prompts", "mcp__handbook__get_prompt"]
```

Declare the server separately in the user's `agent.toml`. Review the command
and its user-asset trust decision before connecting. The equivalent project
settings live in `.nuo/config.toml` or the `mcpServers` map in `.nuo/mcp.json`.
Project settings have a separate trust review. The JSON form takes a command
string and an `args` array.

```toml
[mcp.handbook]
command = ["python3", "-I", "-B", "/absolute/path/to/server.py"]
enable_resources = true
enable_prompts = true
allow_tools = ["list_resources", "read_resource", "list_prompts", "get_prompt"]
allow_resources = ["handbook://travel/v1"]
allow_prompts = ["brief_v1"]
```

- Resources default to enabled. Prompt templates require `enable_prompts = true`.
  The four short operation names above are reserved by the host. They are
  subject to `allow_tools` and `deny_tools` like other tools. Native server
  tools with those exact names are skipped to prevent ambiguous grants.
- Match URIs and template names exactly. `deny_resources` and `deny_prompts`
  take precedence over their allow lists. Each empty allow list permits all
  targets of that type subject to the other checks. Both listing and direct
  lookup enforce the filters. A filtered page can still have a `nextCursor`.
- Prompt arguments are strings. Only text messages with user or assistant
  roles are returned as untrusted tool output. The host rejects system
  messages and embedded resources. A local server runs under the host account.
  Review its implementation separately from these access filters.
- In a new developer thread, open `/tools` and press Enter on a tool to check
  its public name and provider before updating a role. An ASCII
  alphanumeric or underscore server name up to 40 characters keeps its spelling
  unless it contains `__`, ends in `_` or starts with `x0_`. Other names use an
  `x0_` prefix and a stable digest to keep grants distinct. Server admission
  always checks the original name.
- Tool discovery, activation and dispatch all use the role's tool list.
  New built-in developer sessions include `mcp__*`. Existing thread snapshots
  keep their recorded grants. Start a new thread to adopt a changed manifest.

---

## 3. Using and Approving Role Plugins

- Run `/agent` to list built-in and installed roles with their admission status.
- Use `/agent <id>` to switch the current thread's identity, tool selection,
  deny rules and confinement posture. Add `--new` to start a fresh thread.
- Run `/agent revoke <id>` to deny admission and return the active role in
  this thread to its confined posture. The denial also blocks new scheduled
  calls to this role. See [patrol controls](scout-patrols.md#use-installed-roles-without-web-access)
  to cancel work in progress.
- Run `/agent approve <id>` after reviewing the package. Confined roles need
  no initial approval. Approving one clears a denial without granting elevation.

An approval for elevation applies to the current SHA-256 digest. Changing
the manifest or a referenced prompt file requires a fresh approval.
An explicit denial follows the same runtime ID across replacements.
Uninstalling the role clears the decision. When activating a new extension
revision, check its new runtime IDs before editing any schedule grants.

## 4. Automatic retrieval

### Built-in data sources

Add the following table to a role such as `analyst` for read-only access
to authorized documents and file summaries. Resolve duplicate tables by
combining producers in one policy.

```toml
[retrieval]
auto = true
producers = ["knowledge:manual", "artifacts"]
budget_tokens = 1024
max_latency_ms = 5000
```

The local owner manages documents and files with `nuo data` or
`nuo-desktop --client data`. An empty reader list grants access only to
the owner. A reader must match the host's active role or thread ID.
Deny `search_knowledge` or `analyze_artifact` under `[permissions]` to block
the corresponding producer. For files, type a standalone `artifact:UUID`
in the chat. The first valid handle selects a summary. An ID alone carries
no permission. These two sources work with dialogue memory disabled.

### Tool packages and memory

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

Omit descriptor scopes or declare only `read_only`. Use known boolean permissions. Disabling a reader in the session or through a hook also stops automatic reads. A replacement process must still qualify for every local reader mounted from that package before it can receive the next request.

The [Reference Desk example](../../../nuo-lib/examples/local-search/README.md) uses two approved native readers and a private manual. If a reader fails, times out or returns an incomplete batch, its results are discarded as a unit. The host retains other completed batches under the shared item and token limits. A later turn starts a fresh search.

Existing threads retain their saved declaration. After installing a new package, reload plugins and select the role again or start a fresh thread. See [ADR-0014](../adr/0014-round-retrieval.md) for failure and privacy semantics.

## Personal memory

Local owners can use `nuo data request FILE` for `status`, `export`,
`delete`, `clear` and `retain` on a saved or live thread. For example,
substitute the session ID and expected role in this file.

```json
{"kind":"memory","request":{"action":"status","session":"SESSION_ID","role":"analyst"}}
```

Changes require `"confirm":true`. Deleting an exchange by `id` removes its
derived observation. Clearing deletes the bound scope and preserves its
retention policy. Retention uses `seconds` from 1 to 31,536,000, measured
from creation. Existing deadlines can only move earlier. Expired rows
are hidden immediately and swept during subsequent access.

Enable `profile = true` in `[memory]` with a nonempty scope. It defaults to false. Role scope shares the local user's memory across threads in this server instance. Project and session scopes restrict both profile and dialogue. The model provider sees the active profile with each eligible question, even when automatic search is off. Inspect provenance and expiration with `/memory`. The model cannot issue these settings through the recall tool.

```text
/memory pin language English
/memory set occupation software engineer
/memory
/memory forget occupation
/memory clear confirm
```

A repeated key replaces its previous value. Turn writes also recognize short self-descriptions such as "I am researching free will". Use the matching slot name to correct an observation. Forget deletes linked exchanges. Clear affects the current memory scope. Conversation history, legacy copies and backups remain separate. See [ADR-0015](../adr/0015-personal-memory.md) for lifecycle and limitations.

### Optional offline semantic search

Run from the server checkout with Python 3.11+, NumPy and the intended instance's environment. This preparation step downloads and verifies the pinned model and tokenizer. Use a persistent download cache if preferred.

```sh
data="$(nuo-server --print-data-path)"
python3 scripts/dev/prepare-memory-model.py "$(mktemp -d)" "$data/models"
```

Restart the server after installation. Check `/memory` after warmup. Without the weights the profile, keyword search and context reads still work. Developers can set `NUO_TEST_MEMORY_MODEL="$data/models/potion-128m-v1.bin"` for the real Chinese recall and cache test.
