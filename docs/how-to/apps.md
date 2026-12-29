# Run an orchestration plugin on Nuo

Use a development checkout with sibling nuo-lib and nuo-agent sources.
The new SDK and agent APIs require the matching sibling sources until the
next dependency releases. Check out the application examples beside this repository
as `../nuo-ext-review` and `../nuo-ext-scout`. Each depends on nuo-lib for the application
SDK. The daemon has no compile-time dependency on either example.

## Verify a delegated read tool in both execution modes

The [portable guide](../../../nuo-lib/docs/reference/delegated-tools.md) covers
the stock extension, its ABI 4 guest and the independent
`collaboration.delegated_tools` grant. Setup never adds these grants.
Inspect the exact agent, package and tool in the owner diagnostics before
editing the configuration. A pending change still needs a refresh. Revoking
a grant blocks subsequent calls after synchronization. An already executing
native call can still finish.

From `nuo-server-local/`, build the matching CLI and stage the SDK examples in
a fresh directory. The end-to-end test runs an actual native executable
and WASM guest in a disposable server instance with a mock model.

```sh
set -eu
rustup target add wasm32-unknown-unknown
(cd ../nuo-cli-local && cargo build --locked --bin nuo)
out=$(mktemp -d)
python3 ../nuo-lib/examples/stock/stage.py "$out/stock"
export NUO_TEST_BIN="$PWD/../nuo-cli-local/target/debug/nuo"
export NUO_TEST_STOCK_EXT="$out/stock"
cargo test --locked -p nuo-server --test e2e delegated_stock_tool -- --ignored
```

The interactive report must contain the count from JSON. A model-driven
child sees the tool while the grant is active and loses it on revocation. The scheduled
run must store the same count without a model turn. Removing just the
delegated grant must deny the next invocation on the same parent session.

## Create a manual workflow from an installed preset

Connect to the local daemon as its owner. Save a normal user thread and
configure the default model. Install the workflow and activate any bundled
agents and workflow first. For Scout, install and review Web separately,
approve it and configure its reader. The setup flow never approves a tool.

```sh
nuo action --setup
nuo action --setup "$WORKFLOW_DIGEST" survey "$THREAD_ID"
# Inspect the preview, then repeat with the returned review ID.
nuo action --setup "$WORKFLOW_DIGEST" survey "$THREAD_ID" --apply "$REVIEW_ID"
nuo action --inspect survey
# Only after checking the parent thread and costs, request one Scout cycle.
nuo action survey run first-survey
```

Use the workflow digest from the first command. The distribution has a
separate digest. To change the objective, pass the same `--prompt TEXT` on
both requests. Run `nuo action --setup` to see editable fields and defaults.
Pass one `--set KEY=VALUE` for each change. For example, to follow a different
Rust announcement and keep the second preset source, set `ANNOUNCEMENT_URL` to its public HTTPS URL and preview with

```sh
nuo action --setup "$WORKFLOW_DIGEST" survey "$THREAD_ID" \
  --set "sources.1.url=$ANNOUNCEMENT_URL" \
  --set ttl_secs=7200 --set plan.notify=high
```

For a real survey, choose sources covering the same question. Update the
objective, topic and publisher as needed. Review the complete page list.
Keep identical overrides when confirming. Use `sources.count` to resize
the list and supply every column for new rows. Scout needs at least one
survey task per source and one task for synthesis. Raise `plan.max_tasks`
explicitly when adding sources. Choose `plan.max_cost_nano_usd` to set a
lifetime spending cap. A billion nano-USD equals one US dollar. Check route
pricing before relying on cost-based limits.

`plan.cooldown_secs` controls the minimum interval between manual runs.
For periodic runs use the paused-plan flow below. For change feeds and other advanced policy, use a draft.

The preview shows the pinned plan, first simulated decision and new
**server-wide** spawn grants. Other sessions can use these grants too.
If an enabled schedule references a proposed grant, review that policy
separately. Missing dependencies block creation. Newly approved spawn
grants sync automatically into already-loaded hosted sessions without
restarting the daemon; tool approvals still refresh on the next turn.
Resolve any remaining live warnings before running. Check the spending
limit even when the task count is bounded.

Confirmation adds the plan and any approved grants in one configuration
write. The preview includes the exact manual signal and a one-use approval
valid for 15 minutes. Neither step publishes an event, sends a model request
or reads source pages. A changed configuration or review requires a fresh preview.

If the reply is lost, inspect the plan. Repeating the exact confirmation
checks a previous uncertain write against the configuration file and rejects
any second dispatch. An already applied result means the original write
completed. If the result stays uncertain, check the current configuration
before making a new decision. Keep the private `workflow-approvals` directory
in the server data directory with the rest of the instance's durable state.

## Wait for the owner

For an ABI 3 or 4 workflow, pass `--set plan.human_wait_secs=300` on both
setup requests or set `human_wait_secs = 300` in `[schedules.app]`.
The allowed range is 1 to 86400 seconds. A cycle deadline can shorten the
window. Omit this setting or use `off` during an edit to retain unattended
behavior. The workflow then receives no choice immediately.

The local owner can inspect the current question and preview a matching
answer. Replace the example identifiers and the choice with the exact values
returned by the plan.

```sh
nuo action --manage draft
nuo action --manage draft answer --set wait=WAIT_ID --set choice=Keep
nuo action --manage draft answer --set wait=WAIT_ID --set choice=Keep --apply REVIEW_ID
```

To end the attempt, preview `nuo action --manage draft cancel-wait --set wait=WAIT_ID`
and repeat the command with its own `--apply REVIEW_ID`. Desktop offers the same
operations over local IPC. Continuing can incur further costs. Cancelled or expired
questions keep previous charges. No answer grants write access.
See [ADR-0051](../adr/0051-durable-workflow-questions.md) for restart behavior
and [Release Watch](../../../nuo-lib/examples/autonomy/README.md) for a workflow
that crosses two review points in one attempt.

Before upgrading, allow the worker to consume any choice you just confirmed.
Earlier servers saved the label separately from the wait fingerprint. A new
server cancels such a confirmed but unconsumed choice during recovery.
Unanswered questions and submitted forms retain their existing bindings.

Scheduled ABI 4 workflows can request a form with `AwaitForm` under the same
owner response window. Inspect `nuo action --manage PLAN` and preview one
`submit-form` response with the wait ID and every declared field.

```sh
nuo action --manage dispatch-example submit-form --set wait=WAIT_ID \
  --set field.team=Orchid --set field.units=3 --set field.priority=Urgent
```

Check each value before repeating the command with `--apply REVIEW_ID`.
The server accepts the reviewed values once over owner IPC, checks the
deadline and grants again, and resumes the workflow with a `human_form`
receipt. Cancellation requires its own review. Values are stored locally
and the guest may include them in shared reports. Avoid sensitive input.

## Manage a workflow

Run each mutation first without `--apply`. Read its notices and diff, then
repeat the exact command with `--apply REVIEW_ID` from that preview.
Each operation has its own review. If a reply is lost, view the plan again.

```sh
nuo action --manage survey
nuo action --manage survey pause
# After confirming pause, preview an edit.
nuo action --manage survey edit --set ttl_secs=7200
# After confirming the edit, review resumption separately.
nuo action --manage survey resume
```

Pausing can interrupt a running cycle. Wait for the active attempt to settle
before editing. Resume can immediately process pending work. Check linked
plans, default model, permissions and remaining spend first.

For an unused private manual plan, pause it and preview an hourly schedule
with a one-dollar lifetime limit and at most six cycles.

```sh
nuo action --manage survey edit --set plan.every_secs=3600 \
  --set plan.max_cost_nano_usd=1000000000 --set plan.max_runs=6
```

Conversion removes the manual topic and cooldown. The interval can range
from 60 to 31536000 seconds. A pending signal blocks conversion. After the
first claim, use a fresh plan to change the clock. Confirming an edit keeps
the plan paused. Confirming resume can start the first cycle immediately.
An unpriced request can leave incomplete usage and stop further capped work.

To retire a paused plan, preview `nuo action --manage survey archive`.
Remove dependent schedules first. Archiving removes the configuration.
It keeps server-wide agent grants and any ledger. View by ID to read
retained reports and costs, including after uninstall. The ledger keeps up
to 10 hot run reports inline and archives up to 200 older runs in cold
history (see [ADR-0046](../adr/0046-workflow-reports-retention-and-export.md)).
An unused plan without a ledger has no archived record.

## Inspect history, diff cycles, and export evidence

Local owners can query retained hot and cold history, compare cycles, and
generate permission-filtered exports over local IPC:

```sh
# Filter retained runs by conclusion key, status, or cycle range
nuo action --history survey --key version --status verified --from 1 --to 20
# Non-receipt workflows such as Review emit `reported` (completed) and `conflict`
nuo action --history code-review --status reported

# Compare the two newest structured cycles, or two explicit cycles
nuo action --diff survey
nuo action --diff survey 1 2

# Generate a redacted, shareable Markdown or JSON export
nuo action --export survey --format markdown --from 1 --to 5 --out survey-evidence.md
# Restrict export strictly to host-attested receipt-backed `verified` conclusions
nuo action --export survey --format json --from 1 --to 5 --verified-only
```

Exports always strip session IDs, credentials, usage/cost records, internal
workflow state, `owner_only` nominations/diagnostics, and raw unparsed text
reports. `--verified-only` excludes non-receipt `reported` verdicts as well
as unverified/conflict/truncated/expired entries, and fails explicitly when
no host-attested `verified` conclusions match.

### Check the original evidence cycle

The [source review example](../../../nuo-lib/examples/research/README.md)
reads two pages and compares the quotations with the host's receipts.
Check `evidence_cycle` and `observed_at` before treating a result as fresh.
An export for cycle 2 can legitimately include a conclusion from cycle 1.

When carrying a historical `verified` conclusion, set `deferred = true` on
the report and `changed = false` on the conclusion. Preserve the original
evidence cycle, key, value, reason, visibility and ordered evidence records.
The host checks the committed conclusion and looks up missing entries in
retained history. It rejects changed quotes, rewritten timestamps and
attempts to turn conflicting observations into verified conclusions.
If the original evidence is unavailable, gather fresh evidence or withhold
the verdict. Workflows still decide when the research question or the
source material has changed enough to require a new investigation.

## Start with a working example

A standalone server binary can create and verify a workflow offline.
Choose `--kind workflow` for a single workflow using the built-in explore agent.
Choose `--kind extension` to ship your own agent with the workflow.

```sh
nuo-server plugin init nuo-ext-demo --kind extension --id demo
nuo-server plugin pack nuo-ext-demo --out dist
nuo-server plugin verify nuo-ext-demo --cases nuo-ext-demo/cases.json --artifact dist/demo
```

Use an empty output location. The verifier returns JSON and exits with a
failure code on any mismatch. Keep cases in source control outside the
release directory. See the [verification contract](../../../nuo-lib/docs/reference/extension-verification.md).

## Create an agent and find reusable tools

From the server checkout run `nuo-server plugin tools .. read_url`.
Omit the capability to list every package. This indexes local tool.toml
files without launching a daemon or executing package code. Both `web/`
and `nuo-ext-web/` are valid checkout names for the `web` tool package.
Keep only one checkout per package ID in the scanned directory. Install
the built `dist/web/` directory. The last column of `nuo-server plugin list`
shows the display name. Use `plugin list --json` for scripts. Review the
declared permissions and the package implementation before installation.

Create a directory with `nuo-server plugin init investigator --kind agent`.
In the generated `agent.toml`, replace the example dependency and capability
lists with the following entries for a web reader.

```toml
[dependencies]
tools = ["web"]

[capabilities]
tools = ["read_url"]

[bindings.tools]
read_url = { package = "web", version = ">=0.0.1, <1" }
```

Check the definition with `nuo-server plugin check investigator`. Install
the reviewed Web package and agent separately. A dependency declares
which package must exist. The capability list selects individual tools.
Admission, parent permissions and delegated execution can narrow access.
Use `/agent investigator` in the terminal or `nuo thread open --agent investigator`.

## Define a workflow without guest code

Save this as `pair/plugin.toml` and run `nuo-server plugin check pair`.

```toml
schema_version = 1
id = "pair"
name = "Research and review"
version = "1.0.0"
description = "Research a topic and review the evidence."
[orchestration]
abi = 2
strategy = "pipeline"
agents = ["explore", "reviewer"]
state_version = 1
[[actions]]
id = "report"
title = "Latest report"
operation = "report"
```

Install the reviewer definition and authorize both agents before enabling
a plan. Set `agent = "explore"` on the schedule and
`delegates = ["reviewer"]` in its app table alongside the package identity,
digest, state version and at least two tasks. Pipeline shares the first
answer with the reviewer. Choose `parallel` for independent work.
[ADR-0041](../adr/0041-orchestration-strategies.md) describes the boundary.

## Invoke a workflow on demand (`run_workflow`)

Deterministic workflows (`WASM`, `pipeline`, `parallel`) do not require a
`[[schedules]]` entry when you want to run them interactively from a normal
thread. Install the workflow revision, authorize its required roles in
`[collaboration].spawn`, and add the workflow ID (or exact 64-character SHA-256
digest if multiple revisions share an ID) to `[collaboration].workflows` in
`server.toml`:

```toml
[collaboration]
spawn = ["explore"]
workflows = ["review"]
```

Live hosted root sessions gain the `run_workflow` tool automatically without
restart. Subagents never inherit `run_workflow`, preventing recursion. Every
run enforces role admission/tamper revalidation, bounded task counts and
timeouts, parent cancellation, and `StructuredReport` host attestation,
returning a native `UiView` alongside concise model text. See
[ADR-0048](../adr/0048-decoupled-workflow-runner-and-plugin-governance.md).

For interactive calls, omit `max_tasks` and `timeout_secs` to use the workflow's
default task count and a 180-second timeout. Explicit values must be integers
in the ranges 1–16 and 10–600 respectively. Invalid limits fail before role
checks or execution. A deterministic tool call has its own allowance.

The server checks the current revision grant before starting, when a child
slot opens for a task or tool, and before asking an operator or returning a
report. Installing a second revision makes a name-only grant ambiguous
even during a run. Pin the desired workflow digest to keep using that revision.
Withdrawing the grant blocks further dispatch and publication of a success
report. It cannot recall a prompt already sent. Scheduled plans have separate
grants and limits. See [Reorder Desk](../../../nuo-lib/examples/workflow/README.md)
for both execution modes.

[Order Desk](../../../nuo-lib/examples/business/README.md) shows how to save an
order draft through a workflow form and approve submission separately.
Only the local owner program can submit the simulated order. It checks the
current plan and reconciles lost replies by the original approval ID.

## Audit installed plugins and upgrade shared tools safely

Run the offline dependency graph auditor at any time (no daemon required):

```sh
nuo-server plugin doctor
nuo-server plugin doctor --json
```

`plugin doctor` checks all installed tools, agents, providers, workflows, and
staged extensions for corrupt packages, missing tool dependencies, broken
`[bindings.tools]` SemVer constraints, incompatible delegation permissions,
missing tool exports, duplicate tool
name collisions affecting unbound agents, missing workflow agents, and orphaned
activated extension members (`nx-*`). It exits non-zero if any error-level
issue is found.

When upgrading a shared `Tool` package with `nuo-server plugin install DIR --force`,
the server preflight-checks every installed `Agent` package and refuses the
upgrade if it would violate an existing `[bindings.tools]` SemVer range,
drop an export, or exceed the permission ceiling for a delegated tool
required by a dependent agent.

For a third-party static tool on Linux x86_64, use
`nuo-server plugin install DIR --isolated`. Review the installed digest before
approving it. The [isolated tool guide](isolated-tools.md) explains the package
requirements and the additional checks on upgrades. Ordinary `stdio` tools run
with the host account's privileges.

## Build and check

Run in nuo-server after configuring the local dependency graph.

```sh
set -e
rustup target add wasm32-unknown-unknown
cargo build --locked --bin nuo-server
for app in review scout; do
  (
    cd "../nuo-ext-$app"
    cargo test --locked
    cargo build --locked --release --target wasm32-unknown-unknown
    guest="target/wasm32-unknown-unknown/release/nuo_app_$app.wasm"
    if [ "$app" = scout ]; then
      cp "$guest" workflows/scout/app.wasm
      cp "$guest" workflows/scout-discover/app.wasm
    else
      cp "$guest" app.wasm
    fi
  )
  target/debug/nuo-server plugin check "../nuo-ext-$app"
done
```

Distribute the output of `nuo-server plugin pack ../nuo-ext-scout --out dist`.
The host packs the schema 2 manifest, both workflows and all three agent packages
into `dist/scout`. See [ADR-0037](../adr/0037-plugin-contributions.md) and
`nuo-lib/docs/reference/plugin-bundle-v1.md`. Older two-file packages using
`app.toml` keep their existing digest and decision interface. They do not
declare client actions.

To test a guest with no installed roles, feed it an event. This prints one
proposed action and performs no model or page calls.

```sh
target/debug/nuo-server app decide ../nuo-ext-review <<'JSON'
{"abi":2,"instance":"audit","cycle":1,"started":100,"now":100,
 "interval_secs":null,"objective":"Review the proposed change","settings":null,
 "state":null,"remaining":2,"pages":[],"results":[]}
JSON
```

## Install and authorize

With the target daemon running, use local owner IPC. The following
example assumes the matching binaries are on PATH.

```sh
nuo-server plugin install ../nuo-ext-review
nuo-server plugin list --json
# Set DIGEST to the installed revision and SESSION to a saved parent session.
nuo-server plugin draft "$DIGEST" audit-example "$SESSION" > audit-draft.toml
```

Inspect the paused schedule and merge it into the instance's server.toml.
Never redirect the draft into the active configuration. Separately review
the collaboration grants in the source example. Review requires `explore`.
For Scout, install the Web tool package first. Then run `nuo-server plugin install dist/scout`. Use the distribution
digest from `extensions[]` to activate the agents and workflow as shown in
the [Scout guide](../../../nuo-ext-scout/README.md). Authorize
Web and both agents separately. Use the resulting workflow digest from
`bundles[]` when drafting a schedule. Grant the IDs in the draft and
`manifest.agent_bindings`. Short names in source examples are local to the
workflow. Keep the prior plan, workflow and members for rollback.
Installing the package neither activates a schedule nor grants its roles.
Keep credentials out of prompts, settings, reports and state.

## Use the same actions in CLI and Desktop

```sh
nuo action list --json
nuo action --inspect audit-example
nuo action audit-example status
nuo action audit-example report
```

Connect Desktop to the daemon, open **Server plugins**, then refresh.
Choose the plan and action. In-process sessions have no server catalog.
For an event-driven plan, replace `every_secs` with a dedicated
`on_event = "audit-request"` and enable it after review. Once the plan is
watching, use `nuo action audit-example run review-001` or the Desktop run
button. Use the same event ID for a CLI retry. Clock plans have no run
button. Normal attempt, cost and role checks still apply.

### Check a workflow before enabling it

Use `nuo action --inspect PLAN` on the owner machine or refresh **Server
plugins** in Desktop while connected over local IPC. A paused schedule
can be inspected. This reads installed packages and session state without
opening the parent, starting tool processes or submitting inference.

1. Check the parent. A saved thread allows package and grant checks.
   Open it and refresh for the current spawn gate and tool availability.
   A child thread cannot serve as the scheduled parent.
2. Review `collaboration.spawn`, the primary agent and delegates. For
   activated extensions, use the runtime IDs in `agent_bindings`.
   Compare agent origin, admission and workspace requirements before
   approving changes. A loaded session can still hold an older definition.
3. Check each tool dependency, its admission and the requested export and
   version. For example, Scout requires Web's `read_url`. An installed Web
   package can still have a disabled reader. Check its reader settings and
   the parent tool selection in a loaded session.
4. Check the default model route. Verify the parent’s selected model
   separately if it overrides the default. Inspection spends no model tokens
   and cannot verify remote credentials or remaining quota.
5. Review task limits, cost accounting, change-trigger support and the
   remote action list. Recheck after each repair. Diagnostics never
   authorize an agent, grant a tool or replay work.

Inspect the structured result under `runtime.readiness` with `--json`.
Only verified mounted workflows appear in the action catalog. For a missing
binding, compare `nuo-server schedule show PLAN` with the installed workflow
digests in `nuo-server plugin list --json`.

### Diagnose a run

Use **Server plugins** over local IPC or `nuo action --inspect PLAN --json`.
The snapshot shows schedule totals across compatible upgrades and up to
four recent task results, newest admission first. Refresh after a request
to see the new state. A timed-out cycle can include successful tasks.

* If a signal is pending, wait for the cooldown and failure backoff.
  A later signal replaces the pending one. Desktop requires a refresh
  after sending a run request. CLI retries can reuse the same event ID.
* For a timeout, check provider latency and cycle deadlines. Interrupted
  tasks are never replayed. Request a fresh run only after checking
  partial usage and the latest report.
* If accounting is incomplete, verify provider pricing and inspect
  `nuo-server schedule show PLAN` before changing limits. The recorded
  amount can understate spend. Existing incomplete charges stay incomplete.
* A paused plan requires owner configuration. Check spawn grants and any
  upstream dependencies for a blocked plan. A conflicting schedule ID
  requires restoring the original identity or using a fresh ID.

### Share selected actions

Network access defaults to no actions. To share status, add
`remote_actions = ["status"]` inside the relevant `[schedules.app]`.
Use an authenticated Desktop connection or set NUO_TOKEN in the client
environment and run `nuo action --remote "$ADDR" list`. This shares the
action and package metadata with **all** authenticated peers of the
instance. Sharing report exposes retained content and sharing run may
incur provider charges. Remote peers cannot install or remove revisions.

## Switch versions and roll back

1. Keep the current workflow installed. Install the candidate alongside it.
   For a distribution, activate the agents and workflow for both revisions.
   Use the **workflow digests** in `nuo-server plugin list --json` under
   `bundles`. Review the candidate's agent bindings, tool requirements
   and parent permissions. Explicitly authorize the runtime IDs you accept.
2. Set `enabled = false` in the selected schedule. Wait for
   `nuo-server schedule show PLAN` to report `paused`. Resolve any
   interrupted claim with the daemon before proceeding.
3. Set PLAN, OLD and NEW to the schedule ID and two workflow digests.
   Preview, then stop the daemon through its supervisor for apply.
   Avoid concurrent hand edits to server.toml.

```sh
nuo-server plugin switch "$PLAN" "$OLD" "$NEW"
# Stop the daemon before this step.
nuo-server plugin switch "$PLAN" "$OLD" "$NEW" --apply
nuo-server schedule show "$PLAN"
```

Preview and apply both run the candidate's first decision against the
saved checkpoint without upstream evidence. No task is dispatched and no
decision is committed. The JSON receipt includes the first action kind,
bindings, versions, attempt count and reverse digest pair. A successful
probe cannot guarantee future model results or validate every code path.

Apply changes the digest and internal agent IDs in one atomic write.
It leaves the plan paused. Restart the daemon, inspect the binding with
`nuo action --inspect PLAN`, then enable it when ready. Keep both revisions
and their agents through the first new commit and the rollback window.
The previous report remains tied to its original revision.

For rollback, pause again, stop the daemon and run
`nuo-server plugin switch "$PLAN" "$NEW" "$OLD" --apply`.
The old code must accept current state. Attempts, costs, event receipts,
changes and history carry forward. A different state version or unrelated
workflow requires a fresh paused plan and plugin-specific migration.

After checking plan references and rollback needs, remove unused workflows
with `nuo-server plugin uninstall revision DIGEST`. This preserves the
ledger. Uninstalling a staged distribution leaves activated members in
place. Removing a workflow cannot undo a child request already sent.

## Admission and limits

- The schedule must set max_runs and a clock, on_event or on_change. It cannot also
  use team or goal. Every cycle, including an unchanged
  comparison, consumes a schedule attempt.
- The host requires every declared role in the plan's primary role or
  delegates and enforces live collaboration grants and parent permissions.
  max_tasks allows 1–16 child runs per cycle. timeout_secs applies per child.
  Usage includes tool-loop and retry requests. The optional cumulative
  max_cost_nano_usd stops further inference when the known spend reaches
  the limit or accounting is incomplete. A request already admitted may
  exceed the remaining amount. This is not a prepaid provider cap.
- pages allows up to eight distinct public HTTPS URLs, each eligible for one
  direct read per cycle. It does not restrict URLs a model can request with
  its own tools. Restrict the role, tool and network policy separately.
- Use `nuo-server schedule show ID` to inspect app.state, tasks, checks,
  requests, tokens, known cost, incomplete accounting and history. Only
  completed commits replace app.state. A failed commit may include diagnostic
  state. A crash preserves the last committed state and consumes the attempt.

## Bound a cycle and inspect failures

These optional fields belong inside the existing `[schedules.app]` table.

```toml
cycle_timeout_secs = 180
failure_backoff_secs = 600
```

The cycle timeout accepts 1–86400 seconds. It covers all waves and direct
reads from the same claim. The shorter of this deadline and the per-child
timeout wins. A timed-out cycle retains its last committed state. Allow
time for cancellation, accounting, storage and bounded guest execution.

The failure delay accepts 1–3600 seconds. Consecutive failures, timeouts
and interruptions double the delay up to one hour using at most ten reports.
The next eligible time also respects the normal cadence or cooldown.
A success or cancellation resets the streak. A consumed event stays consumed.
Neither setting adds attempts to max_runs. Omit both for the original timing.

Inspect `nuo-server schedule show ID`. During a delay, `backoff_until`
shows the failure gate. `next_due` or `cooldown_until` includes that gate.
The latest 128 model tasks in `app.charges` can include `outcome`,
`elapsed_ms` and `read_status`. Elapsed time is per task and may overlap.
Old records and interrupted reservations may lack timing. A confirmed
read still requires quote and assignment checks by the guest. If
`missing_price` is true, cost is incomplete even when tokens are known.
See [ADR-0042](../adr/0042-workflow-deadlines-and-recovery.md).

## Publish selected changes

For a **new** plan add `tracking = { notify = "all" }` under the schedule
before its app table. Use high for urgent findings only. Off still allows
owner-configured change followers. Omit tracking to keep all output private
to the report and checkpoint. Changing the presence of tracking requires a
fresh ID. Inspect with `nuo-server schedule inbox` and acknowledge with
`nuo-server schedule ack ID ATTEMPT`. The owner receives a passive count.
Only explicit typed findings enter the change window. A report by itself
does not trigger followers.

[ADR-0034](../adr/0034-app-batches-and-publication.md) covers the ABI 2
batch and publication boundaries. A batch can use free global slots. Capped
plans run one child at a time to account for spending before admitting more.
Both modes return receipts in request order. ABI 1 packages remain supported.

## Verify with the real guests

To verify the stock extension through both executors, use sibling checkouts of
`nuo-lib`, `nuo-agent`, `nuo-server` and `nuo-cli` with compatible locked dependencies.
Run from the server repository on a Unix host with the WASM target installed.

```sh
(cd ../nuo-lib && python3 -B -m conformance --suite contracts --suite protocol \
  --suite agent --suite server --require stock-audit=L3)
```

The runner stages the native tool and WASM workflow in fresh storage. Read the
generated matrix and individual results under `../nuo-lib/target/conformance/`.
The following tests exercise the separate review and scout guests.

```sh
(cd ../nuo-ext-scout && NUO_TEST_SERVER_BIN="$PWD/../nuo-server-local/target/debug/nuo-server" python3 -B -m unittest -v)
export NUO_TEST_REVIEW_APP="$PWD/../nuo-ext-review"
export NUO_TEST_SCOUT_APP="$PWD/../nuo-ext-scout"
cargo nextest run --locked --workspace --run-ignored all \
  -E 'test(schedules::app::) | test(schedules::tests::apps::) | test(app::tests::)'
```

The daemon test uses a loopback provider. It covers installation, a veto,
restart and tamper rejection. The guest test supplies deterministic reader
observations. See the [trial record](../dev/internals/scout-app-trial-2026-12-25.md)
for the separate public-page experiment.

## Subscribe to a tracked schedule

Set `on_change = "upstream"` in the receiving schedule instead of a clock.
Use a package with ABI 2 or later and `change_keys = true`. The source must have
tracking enabled in the same session. Cycles are rejected. Give both
schedules their own role grants. Only the latest eligible change is
available after downtime or cooldown. The app receives keys and provenance
without upstream text. The owner still controls what a key may trigger.

The scheduler records consumption before dispatch. A skipped or interrupted
cycle uses one attempt against max_runs. A restart does not replay it.
The host rechecks eligibility before queued child work and settlement.
Lost grants or changed evidence can cancel remaining work. Already admitted
requests can incur charges.

[Inventory Relay](../../../nuo-lib/examples/events/README.md) provides both
ends of a subscription. It shows how to inspect the consumed source attempt
in `history` and separately acknowledge the source's retained alert.

## Inspect a paused schedule

Set enabled to false and wait for active work to settle. Run
`nuo-server schedule snapshot ID` in a private environment. The JSON
format `nuo.schedule.snapshot/1` contains the plan, ledger, acknowledgement
cursor, decisions and applied team policy (null for non-team plans).
Keep this data private. Compare it again before cutover or rollback.
There is no ledger import. Keep the original configuration, installed
packages and database. A snapshot alone cannot restore a deleted plan.

## Limit inference spend and inspect charges

Under `[schedules.app]`, optional positive integer amounts are in nano-USD.

| Field | Scope |
| --- | --- |
| task_budget_nano_usd | One child including retries and tool-loop requests |
| cycle_budget_nano_usd | All children in one schedule attempt |
| max_cost_nano_usd | Schedule lifetime including prior revisions |

The most restrictive remaining allowance applies. A cycle or lifetime
limit serializes children. A task-only limit allows independent children
to overlap. An admitted request can exceed an allowance. Any incomplete
accounting stops further inference under a monetary limit. Direct page
checks use a separate counter.

Inspect `schedule show ID` under `app.charges`. Each entry includes the
cycle, lifetime task number, role, requests, tokens, cost_nano_usd and
incomplete flag. Reservations start incomplete. The latest 128 tasks are
retained in submission order. Lifetime totals remain separate. Older
checkpoints have no retroactive task breakdown.

## Route a scheduled workflow by role

Use the [two-step review example](../../../nuo-lib/examples/multi-model/README.md)
to try the loopback tests or install a native pipeline. In `server.toml`,
set a positive `schedules.app.max_cost_nano_usd` and add the following
owner policy under the same app. Replace the sample identifiers and API
roots with the exact configured destinations before enabling the plan.

```toml
[schedules.app.routing]
private = true
max_nano_per_m = 10000000
fallback_on_rate_limit = false

[[schedules.app.routing.routes]]
roles = ["explore"]
connection = "draft"
provider = "relay-a"
model = "lab/mock-1"
endpoint = "https://draft.example/v1"
allow_private = true

[[schedules.app.routing.routes]]
roles = ["skill"]
connection = "review"
provider = "relay-b"
model = "peer/mock-2"
endpoint = "https://review.example/v1"
allow_private = true
```

The list must cover the plan role and every delegate. Up to eight distinct
connection, provider and model combinations are allowed. An app preset
cannot supply this policy. The entire workflow inherits `private`, including
previous answers in the prompt. Private steps require `allow_private = true`
and cannot supply other schedules via `on_change` or `share_from`. Review
separate tool, page and report grants independently.

Each inference sends only the current text prompt. It uses a static-key
OpenAI Chat Completions route without history, tools, provider hooks or
redirects. The endpoint is the HTTPS API root, with HTTP permitted only
for loopback IP literals. The host checks the resolved destination including
any catalog overrides. It never substitutes the parent session's default.

Add `"explore"` to the second route's roles to let it take over drafting.
Each attempt checks current grants, connection, model availability, rates
and remaining allowances. A local refusal can advance to the next eligible
route. Enable `fallback_on_rate_limit` only if the provider guarantees an
HTTP 429 costs nothing. That refusal counts as one request. Other errors,
missing usage and interrupted requests stop the step.

`max_nano_per_m` caps every published USD rate per million tokens across
tiers and time windows, including cache reads and writes. A `-free` suffix
alone is insufficient. Before sending, the host budgets a full declared
context plus the maximum output at the highest applicable rates. If the
output cap is unknown it budgets another full window. The estimate assumes
accurate declared limits and cache tokens included in the prompt. Settlement
uses reported usage and the price at dispatch. Local connection limits must
be daily or total in USD. The balance check uses a snapshot, so simultaneous
workflows can compete for the same allowance.
