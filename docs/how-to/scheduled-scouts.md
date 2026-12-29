# Run scheduled scouts

Use one role for several independent research tasks. A running Server can
wake a saved parent thread with no attached client. Each occurrence starts
a fresh child and records a local report. A scheduled call may consume
provider tokens and use configured web services.

For signals, research memory and alerts see [Trigger scouts and review changes](scout-events.md).
For adjustable intervals and independent reviews within a fixed attempt
budget, see [Give a scout a bounded research goal](goal-scouts.md).

## Start with a bounded trial

1. Install and configure the Web tool package and a model connection. Use
   a parent role with `spawn_agent`, `search_web` and `read_url` in its
   effective selection. The [collaboration guide](agent-collaboration.md)
   describes the grant intersection.
2. From the Server repository, check and install the
   [Scout package](../examples/scouts/scout/role.toml) on the intended
   Server. The installation step needs a running Server.

   ```sh
   nuo-server plugin check docs/examples/scouts/scout
   nuo-server plugin install docs/examples/scouts/scout
   ```

3. Merge the [two example plans](../examples/scouts/server.toml) into
   `server.toml` under the Server configuration directory. Keep them disabled.
   Preserve existing entries in `[collaboration]` that you still need.
   An explicit `spawn` list replaces the default list.
4. Start a developer thread after configuring the grant and complete a turn.
   Use `nuo thread ls --json` to find its full ID. An empty draft, an ID
   prefix and a subagent ID cannot be used. Replace both placeholder IDs.
   The two plans may target the same parent.
5. Set `max_runs = 1` and `enabled = true` for the first trial. With no
   `at` field the first run is due immediately. Check the report before
   increasing the budget or enabling the second plan.

A minimal recurring example follows. Replace the session ID before enabling.

```toml
[collaboration]
spawn = ["scout"]

[[schedules]]
id = "rust-updates"
enabled = false
session = "REPLACE_WITH_DURABLE_SESSION_ID"
role = "scout"
prompt = "Check official Rust releases in the last 24 hours. Include dates and URLs."
every_secs = 86400
max_runs = 1
timeout_secs = 180
```

## Choose the clock and budget

| Field | Semantics |
| --- | --- |
| `id` | Unique, case-sensitive, 1–48 ASCII letters, digits, underscores or hyphens |
| `session`, `role`, `prompt` | Required. Prompt limit is 32 KiB. The actual role and tools are checked again at dispatch. |
| `at` | Quoted whole-second timestamp with an offset, for example `"2027-01-15T08:00:00+08:00"`. Set only this time field for a one-shot run. |
| `every_secs` | Fixed interval from 60 through 31,536,000 seconds. Combine with `at` for a delayed first run. Fixed intervals do not follow daylight-saving changes. |
| `max_runs` | Positive lifetime attempt limit. Omit for unlimited recurrence. A one-shot permits one attempt. |
| `timeout_secs` | 1–3,600 seconds, default 300. Covers session wakeup, child admission and inference after the durable claim. |
| `enabled` | Defaults to true. False pauses the plan and requests cancellation of active work. |

Keep the Server running, including when clients disconnect. The default
standalone Server stays online. An explicit idle exit or a stopped service
prevents wakeups until the next launch. Up to 64 configured plans share
four scheduler slots and the parent's existing concurrency limits.

The Server watches the owner file and also rechecks it every five seconds.
Use atomic saves. An invalid update suspends the plans until the file is
valid again. The scheduler checks for changes every second. An already
transmitted request can incur costs after cancellation. Changes to the
spawn list restrict scheduled runs on live sessions. To use newly granted
templates or new role package contents, rebuild the parent runtime by
stopping the thread and resuming it or restarting the Server.

## Inspect, pause or retire work

Run these commands under the same Server home. They open the existing
database read-only, including while the Server is offline.

```sh
nuo-server schedule list
nuo-server schedule show rust-updates
```

The JSON list combines the current file with committed state. The list
omits prompts and reports. `show` includes the ten newest reports or
errors, each capped at 16 KiB with a truncation flag. Treat the output as
private, untrusted model content. The child transcript can also contain
the task prompt. Schedule records have their own lifetime and remain in
the Server database after removing the plan or deleting the parent.

| State | Interpretation |
| --- | --- |
| `pending` / `waiting` | Awaiting initialization or waiting for the next due time |
| `running` | A claim has no committed outcome yet. After a crash this persists until recovery. |
| `paused` / `blocked` | Disabled in the file or outside the configured role grant |
| `finished` | No attempts remain. Inspect `last_outcome` for the actual result. |
| `conflict` | The ID already belongs to a different session, role, trigger or tracking mode. Pick a new ID. |
| `archived` | Removed from configuration with its record retained |

Missed intervals collapse into a single catch-up. A long run skips ticks
that pass while it is running. Each claimed attempt counts, including
`failed`, `timed_out`, `cancelled` and `interrupted`. A lost result may
have been billed upstream. Review it before deliberately retrying with a
new ID. A completed one-shot stays completed through a pause or restart.
Stopping a parent alone does not pause a plan. Disable the plan first.

A plain timed child receives the configured task and selected role instructions.
Tracking and change-driven handoffs explicitly enable bounded evidence sharing. Results stay
local. There is no automatic external delivery or background group chat.
See [ADR-0017](../adr/0017-durable-schedules.md) for the recovery rules.
