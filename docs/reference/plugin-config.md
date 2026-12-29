# Server Plugin Configuration

This control plane handles server packages only. Local CLI and Desktop plugins have independent configuration directories, activation and diagnostics.

How an installed plugin's settings are declared, stored, validated, hot-applied
and rendered.

The platform owns the **mechanism**; the plugin owns the **content**. Nothing
in `nuo-protocol`, `nuo-server` or `nuo-cli` names a plugin, a field or a
vendor: a plugin's settings exist because its own manifest declares them
([ADR-0026](https://github.com/runnuo/nuo-lib/blob/main/docs/adr/0026-plugin-owned-configuration.md)).
For the `web` plugin's own backends and credentials see
[`nuo-ext-web/docs/vendors.md`](https://github.com/runnuo/nuo-ext-web/blob/main/docs/vendors.md).

---

## The schema

A tool package declares a `[config]` table in its `tool.toml`. Two shapes:

```toml
[[config.groups]]          # one settings page each
id = "search"
title = "Web Search"
description = "Backend that answers search_web"

[[config.fields]]          # one setting each
id = "search.provider"     # dotted, stable: the wire key and the agent.toml key
group = "search"
label = "Provider"
description = "Search backend"
kind = "enum"              # text | number | bool | enum | secret
default = "exa"
options = [ { id = "exa", label = "Exa", description = "Hosted semantic search" } ]

[[config.fields]]
id = "search.tavily.token"
group = "search"
label = "API token"
kind = "secret"
env = "TAVILY_API_KEY"                     # consulted before the credential store
required = true                            # readiness-gating while visible
when = { field = "search.provider", equals = "tavily" }
```

`number` fields carry `min`, `max`, `step` and an optional display `unit`. A
`secret` field never declares a default. `when` makes a field apply only while
another (top-level, non-secret) field holds a given value.

The schema is validated when the package is inspected: duplicate or malformed
ids, an enum without options, a default that is not a legal value, a condition
on a field that does not exist or on an impossible value, `min > max` and a
secret with a default are all refused at install time rather than surfacing as
a broken settings page later.

## Where the values live

| What | Where | Written by |
| :--- | :--- | :--- |
| Non-secret values | `agent.toml`, `[plugins.<id>]` | `UpdatePluginConfig`, or hand-edited |
| Secrets | `credentials.toml`, `[plugins.<id>]` (0600) | `UpdatePluginConfig` |
| Secret from the environment | the field's `env` variable | the operator |

```toml
# agent.toml
[plugins.web]
"search.provider" = "searxng"
"search.endpoint" = "http://localhost:8080/search"
timeout_secs = 20
```

Resolution precedence for a secret is **environment variable > credential
store**. A stored key the schema no longer declares, a value that no longer
validates, or a secret written into `agent.toml` is dropped with a warning and
the default applies — a plugin upgrade never bricks a session.

## Control plane

| Request | Reply | Effect |
| :--- | :--- | :--- |
| `QueryPluginConfig` | `PluginConfigSnapshot(Vec<PluginConfigView>)` | Every installed plugin that declares a schema: schema, effective values (defaults applied) and secret states (`environment \| stored \| missing`). Secret text never crosses the wire. |
| `UpdatePluginConfig(PluginConfigUpdate)` | `PluginConfigUpdated(PluginConfigView)` | Validates, persists and hot-applies one plugin's change. |

`PluginConfigUpdate` carries `plugin_id`, `expected_revision`, an optional map
of `values` and an optional list of `secrets`:

- `expected_revision` is a compare-and-swap against **that plugin's** revision;
  a stale writer is refused rather than merged.
- `values`: field id → value. `null` clears the stored override so the schema
  default applies again; absent fields are untouched.
- `secrets`: `{ field, value }`; an empty value clears the stored secret.

Values and secrets may be applied in one update. Values and secrets are
validated before anything is written: a secret on the `values` channel, a
non-secret on the `secrets` channel, an undeclared field, a value outside its
declared options or bounds, or an empty patch are all refused with nothing
persisted. Only the plugin table being edited is taken from memory when
`agent.toml` is rewritten; every other table comes from disk.

The resolved map reaches the plugin process as
`ToolInvocationMeta::plugin_config` (a flat `field id -> value` object, secrets
included) when the package manifest grants `permissions.config = true`. The
host mounts each plugin once per session and the resolved configuration is read
on every call, so a change reaches the next call without rebuilding the toolset.

## Readiness and budgets

A tool descriptor can derive both from the plugin's own configuration:

```json
"availability": { "config_ready": { "group": "search" } },
"timeout_rule": { "kind": "config_timeout", "field": "timeout_secs", "grace_ms": 60000 }
```

- `config_ready` — the tool is available while every **required** field of that
  group that is **currently visible** holds a usable value. A group with no
  required visible field is ready. A package that declares a readiness group it
  cannot evaluate is never ready (fail closed).
- `config_timeout` — the call budget is the named bounded `number` field
  (seconds, clamped to its declared bounds) plus `grace_ms`. If the field holds
  no number, `timeout_ms` applies.

`availability: "always"` remains the default for packages with no schema.

## Settings surface

There are exactly two surfaces, and both go through `UpdatePluginConfig`:

1. **TUI**: `Alt-,` (the Settings tab). The left nav is generated — the
   client-owned pages (`Appearance`, `Components`), one page per configuration
   group every installed plugin declares, and `System & Info`. A plugin page's
   rows are the group's currently visible fields in schema order: an `enum`
   opens a picker, a `secret` or `text` opens the one-field editor (a secret is
   edited blank), a `number` steps by its declared step and wraps at its
   ceiling, a `bool` toggles. When a required visible field is unsatisfied the
   page says so and names the field.
   `nuo settings <page>` (or `NUO_SETTINGS_NAV`) accepts a page slug
   (`web/search`), a built-in alias (`theme`, `info`), a group id, a group
   title, a plugin id (its first page) or a position; the name is resolved once
   the server's snapshot arrives.
2. **`agent.toml`** (hand-edited). Behavior only; secrets belong in
   `credentials.toml` or the environment.

The panel is a *view* of the server's snapshot, not a second source of truth:
opening Settings sends `QueryPluginConfig`, and every ack
(`PluginConfigUpdated`) re-renders from persisted state. There is no CLI
subcommand and no flag that writes this configuration — the CLI stays
declarative by design.

## Adding a configurable plugin

1. Declare `[config]` in the package's `tool.toml`, and grant
   `permissions.config = true` if the plugin reads its settings at call time.
2. Read `ToolInvocationMeta::plugin_config` (a flat object keyed by field id),
   applying the same defaults the schema declares.
3. Optionally declare `config_ready` / `config_timeout` on the tool
   descriptors.

Nothing in `nuo-protocol`, `nuo-server` or `nuo-cli` changes.
