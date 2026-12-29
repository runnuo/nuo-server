# Trigger scouts and review changes

The [event example](../examples/scouts/events.toml) uses two instances of
one [Scout role](../examples/scouts/scout/role.toml). A local release signal
asks the first to check an official source. A change starts an independent
review. Only high-priority review findings produce an alert.

For a scout that chooses its own follow-up and sends a final report even
after a quiet run, see [Give a scout a bounded research goal](goal-scouts.md).

For two independently installed workflows, see
[Inventory Relay](../../../nuo-lib/examples/events/README.md). A workflow
subscriber receives only the changed keys and their provenance. A plain text
subscriber receives the selected findings framed as untrusted evidence.

## Run the example

1. Follow the [scout setup guide](scheduled-scouts.md) to install the role
   and Web tools, select a model and create a durable parent thread.
2. Merge the example into the Server's `server.toml`. Keep a single
   `[collaboration]` table. Replace both placeholder session IDs with the
   same full ID. Confirm the parent can already spawn `scout`. A new grant
   or updated package may require recreating that session runtime.
3. Both plans start disabled. Set `enabled = true` on both. Each has an
   independent attempt budget. For a first trial set both limits to one.
4. Emit a local signal under the same instance home. Each accepted run can
   spend provider tokens and use configured web services.

```sh
nuo-server schedule emit rust-release release-2027-01
nuo-server schedule list
nuo-server schedule show rust-watch
nuo-server schedule show rust-review
nuo-server schedule inbox
```

The first command returns `accepted` and an opaque token. It does not wait
for research to complete. A duplicate producer ID returns `accepted=false`.
When the daemon is offline the latest signal waits for the next start.
This command provides a local integration point for a release hook. The
example does not install a feed listener or open a public endpoint.

When `inbox` includes a batch for `rust-review`, use its exact attempt
number to acknowledge that batch and all earlier ones for that plan.
For example, to acknowledge attempt 3, run the following command.

```sh
nuo-server schedule ack rust-review 3
```

An acknowledgement never dismisses newer batches. It has no effect on
the research memory. Checking a thread, listing alerts or showing a report
does not mark it read. The operator can review retained alerts even if
the plan is paused, archived or the daemon is offline.

## Choose a trigger

| Configuration | Behavior |
| --- | --- |
| `at`, `every_secs`, or both | A time-based plan, optionally with tracking |
| `on_event = "rust-release"` | Watch one case-sensitive local topic |
| `on_change = "rust-watch"` | Watch the last committed change from a tracked plan in this session |
| `cooldown_secs = 60` | Minimum interval between event claims, default 60, range 1–86,400 seconds |

Use exactly one trigger type. A topic can wake several plans. An
`on_change` plan needs one source. Cycles and cross-session references
are rejected. To switch the trigger, target role, session or whether a
plan tracks findings, choose a fresh schedule ID. Notification settings
can change on the same tracked plan.

Topics have 1–48 ASCII letters, digits, underscores or hyphens. Producer
IDs use the same characters with a 128-character limit. Only declared
topics accept signals. The CLI remembers the last 64 distinct IDs per
topic. Use stable IDs for retries and a new one for each genuine update.
Event IDs stay outside model prompts. Do not put secrets in IDs.

A burst while paused, offline, busy or cooling down results in a single
check of the latest state. A new subscriber can see an existing latest
signal or change. Use a fresh topic for a clean start. A claimed event is
consumed even if the provider fails or the server crashes. Inspect the
report before deliberately issuing another event. Each worker checks local
signals about once per second when eligible. A downstream change normally
wakes its subscribers as soon as it commits.

Each follower saves its own consumption marker with the attempt. The owner
can acknowledge an alert before or after a follower runs. Neither action
updates the other's progress. Recovery rejects a missing or inconsistent
marker for an existing event claim. Inspect the ledger before attempting
repairs, since clearing the marker could repeat a dispatch.

Before starting a queued review and before accepting the result, the server
checks that the source plan, grants and selected findings are still current.
If a newer change replaces a batch during review, the old result is discarded.
Already dispatched work may still incur charges.

## Track evidence and select alerts

Set `tracking = { notify = "high" }` on a new plan to enable memory.
The runtime appends the response contract and selected earlier findings
to the configured task. Ordinary plans continue to return free-form text.

| Policy | Local inbox and session notice |
| --- | --- |
| `off` | Keep memory and changes, with no alerts |
| `high` | Alert only for high-priority changes, the default when tracking is enabled |
| `all` | Alert for every new or changed finding |

[Goal plans](goal-scouts.md) also deliver a completion alert with `high` or
`all`, even when no finding changed.

For an event plan the model returns a single JSON object. A hypothetical
release could produce this finding.

```json
{"findings":[{"key":"compiler-stable","summary":"Version 4 requires a migration.","url":"https://example.org/releases/4","priority":"high"}]}
```

A valid empty answer is `{"findings":[]}`. A batch can contain up to 12
unique keys. Each key must match `^[a-z0-9][a-z0-9._-]{0,95}$`. Summaries
are limited to 768 UTF-8 bytes after whitespace normalization. Source URLs
are limited to 2,048 bytes and must be absolute HTTP or HTTPS URLs without
credentials. Priorities are `low`, `normal` and `high`. Oversized or malformed
answers fail the attempt without updating memory or triggering a review.
The parser caps the answer at 32 KiB and the escaped change set at 12 KiB.

Each plan retains up to 64 distinct findings. Its next prompt includes
up to 4 KiB of recent observations as untrusted JSON. New keys and changes
to the normalized summary or exact URL count as changes. Priority alone
does not count. Missing items stay in memory until displaced. Paraphrases
and different URL spellings can produce repeat reports. Use stable keys,
canonical links and consistent wording. Review the cited sources yourself
before acting on a model's assessment.

## Read the result

`watching` means the configured plan can wait for an event. It does not
prove that the daemon is running. `remembered` counts stored subjects.
`history[0].changed` is the newest successful tracked run's change count
when that run is at the head of history. `latest_change` shows the most
recent nonempty set even after quiet runs. An untracked review can
inspect upstream evidence but cannot produce a structured alert.

An attached client gets a session-specific reminder with counts and a
command. Reconnecting can surface the newest eligible unread batch again.
Use the inbox for full evidence. It retains the last ten alert batches
per plan, independently of report retention. Older unread batches can
therefore expire. No email, web callback or external message is sent.
See [ADR-0018](../adr/0018-scout-events-and-findings.md) for delivery and
recovery semantics.
