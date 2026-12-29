# Give a scout a bounded research goal

Use the [Rust release example](../examples/scouts/goal.toml) to find out
whether the latest stable Rust release requires migration work. The scout
can choose what to check next, ask a reviewer to verify a finding or stop
early. The Server runs one step at a time and enforces a shared budget of
six attempts. You can close the client while the Server is running.

To survey several domains in parallel and combine their findings in one
report, see [Run a scout team](scout-teams.md).

## Set up a paused trial

1. Follow the [scheduled scout setup](scheduled-scouts.md) to configure a
   model and the Web tool package. The parent needs `spawn_agent`,
   `search_web` and `read_url` in its effective selection.
2. From the Server repository, check the [Scout](../examples/scouts/scout/role.toml)
   and [Reviewer](../examples/scouts/reviewer/role.toml) packages. Install any
   missing roles on the running Server.

   ```sh
   nuo-server plugin check docs/examples/scouts/scout
   nuo-server plugin check docs/examples/scouts/reviewer
   nuo-server plugin install docs/examples/scouts/scout
   nuo-server plugin install docs/examples/scouts/reviewer
   ```

3. Merge [goal.toml](../examples/scouts/goal.toml) into the Server's
   `server.toml`. Keep `enabled = false`. Use one `[collaboration]` table
   and include both `scout` and `reviewer` in `spawn`. An explicit list
   replaces the default grants. Preserve any other roles you need.
4. Start a developer thread after granting both roles and complete a turn.
   Use `nuo thread ls --json` to find its full durable ID. Replace
   `REPLACE_WITH_DURABLE_SESSION_ID` in the plan. An existing thread may
   need its runtime rebuilt to pick up new grants or packages.
5. Run `nuo-server schedule show rust-release-goal` under the same Server
   home. Check the session ID, budget and `paused` state. Set
   `enabled = true` when ready. The first attempt is due immediately in
   this example. Each attempt can spend provider tokens and use web services.

## Choose the limits

The schedule's `prompt` is the objective. A goal requires tracking, a
recurring `every_secs` clock and an explicit positive `max_runs`. Use
`at` to delay the first attempt. For a local signal or a change in a
different plan, use an [event plan](scout-events.md) instead.

| Field in `[schedules.goal]` | Operator control |
| --- | --- |
| `domains` | Supply 1–16 distinct research labels. Each uses 1–48 ASCII letters, digits, underscores or hyphens. Labels such as `compiler` and `cargo` do not restrict which websites the Web tools can reach. |
| `delegates` | Omit for a solo scout. Otherwise list up to eight distinct read-only role IDs. Exclude the controller's role, `debug` and `title`. |
| `min_interval_secs`, `max_interval_secs` | Set both bounds. The minimum must be at least 1 second. The maximum is 31,536,000 seconds. The base `every_secs` must be at least 60 seconds and lie within the bounds. |

The host must grant the controller and **every** listed delegate. Removing
even an unused delegate's grant blocks the whole plan. A listed role cannot
grant itself tools or permission to spawn another child.

## Follow a decision

The first attempt goes to the controller, `scout`. The Server adds the
response format to the prompt. A valid controller reply might look like this.

```json
{
  "findings": [],
  "report": "No new compiler release was confirmed. Check again in one hour.",
  "decision": {"action":"monitor","domain":"compiler","after_secs":3600}
}
```

Use one JSON object with exactly these fields. Follow the
[finding format](scout-events.md#track-evidence-and-select-alerts) for
each item. The nonblank `report` gives progress or conclusions in at most
4,096 UTF-8 bytes. The controller selects one decision.

| Example `decision` | Next step |
| --- | --- |
| `{"action":"monitor","domain":"compiler","after_secs":3600}` | Survey the chosen topic again in one hour. |
| `{"action":"investigate","domain":"cargo","key":"cargo-migration","after_secs":600}` | Have the controller follow up on this finding in ten minutes. |
| `{"action":"delegate","domain":"compiler","key":"rust-stable","role":"reviewer","after_secs":60}` | Ask the reviewer to check this finding in one minute. |
| `{"action":"stop"}` | Finish with the current report. The decision accepts no other fields. |

The domain and delegate must appear in the plan. A key must exist in the
plan's memory after applying this reply's findings. A newly observed key
qualifies immediately. Delays are whole seconds within the bounds and
start when the Server settles the current attempt.

Delegation requires at least three attempts remaining, including the
current one. For example, attempt 4 of 6 can request a review. Attempt 5
then returns only a findings object, such as `{"findings":[]}`. After a
successful review the Server waits `min_interval_secs` and returns the
original claim and the result to the controller for attempt 6. The reviewer
can return only the assigned key or an empty list. An empty list leaves
the claim unverified. The reviewer makes no scheduling decision. Inspect
`history[n].review.original` and `history[n].review.result` for the comparison.
The controller should give its conclusions on the last attempt.

The attempt limit counts child runs. Each can involve several provider
calls and tools. Set spending limits separately. A change subscriber has
its own budget. A failed, interrupted or invalid step still spends an attempt. If budget
remains, the controller resumes after `every_secs`. The Server does not
replay the failed step. A valid `stop` or exhaustion of the attempt budget
ends the plan.

## Review the outcome

```sh
nuo-server schedule list
nuo-server schedule show rust-release-goal
nuo-server schedule inbox
```

Even before the first run, `show` includes the policy in `goal.policy`.
Use `goal.remaining` to check the unused budget and `goal.pending` to see
the decision awaiting dispatch. While work continues, `goal.progress`
holds the latest valid controller report, if available.
`history[n].attempt.focus` shows the focus assigned to an earlier attempt.
The newest attempt is at index 0.

On completion, `goal.completion.reason` is `stopped` or `budget_exhausted`.
Check `goal.completion.report` and `goal.completion.report_attempt` to see
which controller attempt supplied the last valid report. A failed final
attempt can leave an earlier report in place. Verify its claims against
the cited sources before acting.

With `notify = "high"` or `"all"`, completion produces a local alert even
without new findings. Each terminal inbox item includes `completion` with
the reason and the most recent valid controller report. The report can be
`null` if no controller reply was valid. With `"off"`, inspect `show`
directly. To acknowledge an inbox item, use its exact attempt number.
For example, if the item is for attempt 6, run the following command.

```sh
nuo-server schedule ack rust-release-goal 6
```

Set `enabled = false` to pause. You can change `timeout_secs`,
`tracking.notify` and `enabled` in place. Use a fresh schedule ID to
change the objective text, goal settings, attempt budget, thread, role or
clock. Pausing and restarting do not replenish spent attempts.
