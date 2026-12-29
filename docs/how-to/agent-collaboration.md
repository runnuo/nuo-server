# Create a child or consult an existing session

Start with a separate test configuration. The examples use the Server
configuration directory containing `server.toml`. A headless CLI and a
Desktop connected over Wire use this host. Desktop Local has its own
composition root and does not mount these tools.

For unattended timed work, see [Run scheduled scouts](scheduled-scouts.md).

## Choose a collaboration pattern

| Goal | Host grants | Model action |
| --- | --- | --- |
| Assign several independent research tasks | One entry in `spawn` per allowed role | Call `spawn_agent` once per task, reusing the role as needed |
| Run a deterministic multi-step workflow on demand | Workflow ID or digest in `workflows`, plus required roles in `spawn` | Call `run_workflow` with the workflow ID and objective |
| Collect reviews through a hub | One outgoing link to each reviewer | Delegate to each reviewer and combine the replies |
| Pair two peers without a board | Two opposite links | Each peer can initiate requests |
| Share a topic or claim work as a swarm | One group of existing session IDs | Subscribe, post findings, or claim a task on the board |

Creating a child does not register a peer endpoint. For a group of scouts
that can exchange findings, start separate hosted sessions and grant their
session IDs access to the group. Peer grants follow the session across role
switches. Only grant them to sessions trusted to share the submitted text.

## Limit creation to one role

Install a validated [Role Plugin](role-plugins.md). For a minimal example
put this in `roles/scout/role.toml` under the configuration directory.

```toml
schema_version = 5
id = "scout"
name = "Scout"
version = "0.0.1"
description = "Check public sources and report findings with URLs."
workspace = "unbound"
instructions = "Check public sources and return findings with URLs. Identify uncertainty."

[dependencies]
tools = ["web"]

[capabilities]
tools = ["search_web", "read_url"]

[permissions]
confined = true
```

Install and configure the web tools for actual web research. In
`server.toml`, set the host grant.

```toml
[collaboration]
spawn = ["scout"]
```

Start a new developer session. The parent must have `spawn_agent` and the
web tools in its effective selection. The model can now issue this call.

```json
{"role":"scout","description":"Review release notes","prompt":"Find the project's latest release notes and cite the official URL."}
```

Each call creates a new task instance. Add `"background":true` when
advertised to receive a job ID. The receiving template is read-only,
cannot spawn again and receives no MCP or peer tools. The parent and
child deny rules both apply. Installation alone never authorizes
creation. Missing, unapproved or workspace-incompatible packages are
excluded. See the server log for omissions.

Omitting `spawn` keeps `explore`, `debug` and `skill`. The built-in
`debug` preset can run commands when the parent permits them. Those
commands can write files. Use an explicit list to exclude it. The internal
`title` preset is unavailable. Use `spawn = []` to disable the tool.
The schema requires an explicit role when `explore` is absent. The catalog
is a session assembly snapshot. Recreate the session runtime after changing
it. Restarting the daemon and resuming the thread also rebuilds it.

## Connect existing sessions

Use actual session IDs from the [thread list](manage-threads.md). Replace
the example IDs below in the same `[collaboration]` table. Apply the
configuration and resume the sessions on the same Server in the same
canonical workspace. Restarting the Server loads all changes. A host
calling `ThreadRegistry::reload_runtime` can apply peer grants to live
sessions. No Cargo feature is needed.

```toml
[collaboration]
spawn = []
links = [["editor", "reviewer"], ["editor", "analyst"]]
groups = [["reviewer", "analyst", "researcher"]]
```

Each link has a sender followed by a receiver. The editor can ask two
peers for independent reviews. The three group members can consult one
another and share their own board. The editor has no board access.
Without explicit links or groups, peer collaboration is disabled.

Use `list_peers` for currently reachable addresses. A consultation sends
the provided text to the receiving session's provider and can incur
charges there. It exposes no conversation history, connectors or workspace
tools. Use `delegate_to_peer` for a single request.

```json
{"peer":"agent://local/session/reviewer","task":"Review the following premise for logical gaps ..."}
```

## Run a deterministic workflow on demand (`run_workflow`)

For repeatable multi-step pipelines, parallel reviews, or WASM orchestration
without authoring a background `[[schedules]]` entry, explicitly grant
installed workflow revisions in `[collaboration].workflows` alongside the
roles they require in `[collaboration].spawn`:

```toml
[collaboration]
spawn = ["explore"]
workflows = ["review"]
```

Changes to `[collaboration].workflows` sync automatically to live hosted
sessions without restart. If multiple revisions share the same workflow ID,
logical ID resolution fails closed and you must pin the exact 64-character
SHA-256 revision digest from `nuo-server plugin list --json`.

```json
{"workflow":"review","objective":"Review the timeout default change from 30s to 60s"}
```

Each invocation re-verifies the workflow digest on disk, revalidates every
required role against `[collaboration].spawn` and admission, runs child tasks
through `SpawnRuntime` without exposing `run_workflow` to subagents (no
recursion), attests any `StructuredReport`, and returns both model-facing
text and a native `UiView`. See [Run an orchestration plugin](apps.md) and
[ADR-0048](../adr/0048-decoupled-workflow-runner-and-plugin-governance.md).

## Coordinate workers on a board

1. Call `list_channels` and copy the group channel ID. Use `open_channel`
   for a child path under that ID. A group can open 32 subchannels.
2. Use `subscribe_to_channel` with `all`, `mentions_only`, `manual` or
   `filtered` and optional keywords. Notices are best effort. They do
   not trigger inference.
3. Post a finding with `publish_to_channel`. Include `"task":true` for a
   claimable work item. Use `read_channel` and the optional `after` sequence
   to inspect entries. Messages are limited to 32 KiB and 64 mentions.
4. A worker calls `update_channel_task` with the channel ID, numeric
   `seq` and action `claim`. Only the successful owner should proceed.
   Publish the result and use `close`, or use `release` to return the item.
   Read the board again to observe state changes.

A departing or replaced session releases its open claims. Each channel
retains the last 512 entries in memory. Eviction also drops the associated
claim. Changes to group membership or workspace select a separate board.
Do not use claims for exactly-once external side effects or durable queues.

See [ADR-0016](../adr/0016-agent-collaboration.md) and
[ADR-0048](../adr/0048-decoupled-workflow-runner-and-plugin-governance.md)
for the boundaries.
