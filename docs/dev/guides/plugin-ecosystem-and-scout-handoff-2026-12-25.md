# Plugin ecosystem and Scout engineering handoff · 2026-12-25

**Current status: Stages 10–12, live-environment acceptance, legacy executor migration and rollback drills, and ecosystem closeout are all complete in the development tree and have passed full-workspace regressions, pending integration into the release tree `../runnuo-release/` as needed.** (This document was initially drafted after Stage 9; Part 1 below preserves the original handoff baseline and boundary overview, while Section 5 of Part 1 and Section 4 of Part 2 have been updated with closeout acceptance results.)

- [Part 1: Plugin ecosystem platform and existing plugins](#platform)
- [Part 2: Scout engineering progress and follow-up tasks](#scout)

<a id="platform"></a>

## Part 1: Plugin ecosystem platform and existing plugins

### 1. Preserve the development workspace first

This document uses `runnuo/workspace/` as the development workspace root. Cross-repository documentation links resolve assuming sibling checkouts. When browsing the server repository standalone, open the target source files using the repository name and path in each link.

| Repository | Branch and HEAD at handoff | Usage |
| --- | --- | --- |
| `nuo-lib`, `nuo-agent` | Single worktree `main`, at `7de5288` and `bf1ccea` respectively | Edit shared contracts and the execution engine |
| `nuo-server`, `nuo-cli`, `nuo-desktop` | Development tree `local`, at `5ebeaa3`, `d0514cc`, and `71bf0cc` respectively | Edit code and docs and run tests in the development tree |
| `nuo-ext-*` | Separate Git repositories | Check version, worktree, and untracked files per package |
| Three hosts under `../runnuo-release/` | Release tree `main` | Use only when explicitly asked to integrate, sync, or release |

**The HEAD revisions above are the historical Stage 9 handoff baseline.** As of Stage 12 closeout, all core repositories and extension repositories (including `nuo-ext-scout`, `nuo-ext-review`, `nuo-ext-philosophy-corpus`, `nuo-ext-web`, and the 3 standalone Agent repositories migrated to `agent.toml`) have standalone commits; only the three hosts plus `nuo-agent` and `nuo-ext-web` (which depend on the local SDK) keep unstaged local Netune pins and generated `Cargo.lock` files. Follow workspace `AGENTS.md` and `WORKTREES.md`.

Run this read-only inventory from the workspace root.

```bash
for repo in nuo-lib nuo-agent nuo-server nuo-cli nuo-desktop nuo-ext-*; do
  printf '\n%s\n' "$repo"
  git -C "$repo" status --short --branch --untracked-files=all
  git -C "$repo" worktree list
done
```

### 2. Four boundaries to understand first

| Concept | Current convention | Common pitfalls during handoff |
| --- | --- | --- |
| Extension vs. contribution | Users install an extension. An extension can provide one or more capabilities: Agent, tool package, Provider, or Workflow. Bundles declare members under `[provides]` | The host classifies by actual member contributions. Repository name, package ID, tool invocation name, and runtime ID each serve a distinct role |
| Agent definition vs. instance | `agent.toml` describes a definition. The runtime constructs an instance with its own identity. A session holds durable history; a task identifies one unit of work | Legacy `role.toml` and the persisted `role` field remain for compatibility. A template name cannot address a specific live instance |
| Creation vs. communication | `SpawnCatalog` selects delegatable definitions, and the runtime manages child tasks. ACP delivers messages to existing instances or sessions; the host enforces directed delegation, rooms, and shared-channel permissions | Installing an Agent does not automatically grant spawn permission. Establishing a communication relationship does not grant access to files, session history, or control over child tasks |
| Workflow vs. plan | A workflow declares policy and actions. A plan binds a specific workflow digest, parent session, inputs, trigger, and budget. The ledger stores execution state per plan | One workflow can have multiple plans. Installing, activating, approving, authorizing, creating a plan, and requesting a run are distinct operations |

Protocols are split into three layers. Agents communicate over [ACP v1](../../../../nuo-lib/docs/reference/acp-v1.md). CLI and Desktop request control actions from Server over Wire. Workflows receive events and return decisions under the [workflow contract](../../../../nuo-lib/docs/reference/plugin-bundle-v1.md). Standard Agent execution loops remain managed by the engine. Sequential `pipeline`, concurrent `parallel`, and WASM workflows share the host's scheduling, authorization, usage accounting, and recovery mechanisms.

### 3. Where changes belong

| Location | Responsibilities and entry points |
| --- | --- |
| `nuo-lib` | [Shared protocol](../../../../nuo-lib/crates/nuo-protocol/src/plugin/), [Agent definition](../../../../nuo-lib/crates/nuo-protocol/src/agent_definition.rs), [SpawnCatalog](../../../../nuo-lib/crates/nuo-protocol/src/spawn.rs), [workflow SDK](../../../../nuo-lib/crates/nuo-app-sdk/src/lib.rs), `nuo-tool-sdk`, `nuo-provider-sdk`, `nuo-ui-view` |
| `nuo-agent` | Agent execution, child-task lifecycle, tool execution, and authorization. See [ADR-0016](../../adr/0016-agent-collaboration.md) for creation, delivery, and permission boundaries |
| `nuo-server` | [Plugin host](../../../crates/nuo-plugin-host/src/) handles validation, packing, installation, member binding, and WASM execution. [Schedules module](../../../src/schedules/) handles configuration, ledgers, budgets, recovery, and reports. [Connection entry point](../../../src/transport/serve/connection.rs) separates local-owner and remote permissions |
| `nuo-cli`, `nuo-desktop` | [CLI action entry point](../../../../nuo-cli/src/commands/action.rs), [Desktop forms](../../../../nuo-desktop/src/ui/overlays.rs), [state reducer](../../../../nuo-desktop/src/state/reducer.rs), [backend bridge](../../../../nuo-desktop/src/backend/bridge.rs). Both clients consume the same contract; final validation belongs to Server |
| `nuo-ext-*/` | Plugin authors own domain rules, prompts, member dependencies, presets, and verification tests. Implement new domain behavior in standalone repositories rather than teaching the three hosts to recognize a specific plugin ID |

When building a new extension, start with [naming](../../../../nuo-lib/docs/reference/extension-naming.md), [common metadata](../../../../nuo-lib/docs/reference/extension-metadata.md), [capabilities and member binding](../../../../nuo-lib/docs/reference/extension-provides.md), and [verification standards](../../../../nuo-lib/docs/reference/extension-verification.md). Run `nuo-server plugin tools . read_url` from the workspace root to locate existing implementations. Developers reuse tools from local source directories without running a hosted registry. Tool-package dependencies, invocation names, implementation versions, and runtime grants are checked independently.

### 4. Plugin ecosystem inventory

Counted from the root manifests of 21 standalone source repositories at handoff. The table below reflects repository presence and declared capabilities; it does not verify external service accounts, quotas, or online availability. Every repository lives at `nuo-ext-<name>/`.

| Category | Count | Names and purpose |
| --- | ---: | --- |
| Provider | 11 | `antigravity`, `chatgpt-plan`, `commandcode-goat`, `deepseek-api`, `github-copilot`, `glm-coding-plan-cn`, `kimi-code`, `opencode-go`, `opendesign-go`, `openrouter-api`, `qianwen-token-plan` |
| Tool package | 5 | `code-query` code search, `filesystem` file operations, `philosophy-corpus` corpus search, `shell` command execution, `web` web search and reading |
| Standalone Agent definition | 3 | `developer`, `operator`, `philosophist`. All migrated to canonical `agent.toml` (the host retains legacy `role.toml` compatibility tests) |
| Standalone workflow | 1 | [Review](../../../../nuo-ext-review/) v0.3.0, using built-in Agents and emitting structured review reports (`reported` / `conflict`) to validate the generic non-Web contract and billing |
| Extension bundle | 1 | [Scout](../../../../nuo-ext-scout/) provides three Agents (`scout`, `discoverer`, `reviewer`) and two workflows (`scout`, `scout-discover`), depending on the external Web tool package |

### 5. What the platform has delivered

| Area | Delivered capabilities | Implementation |
| --- | --- | --- |
| Publishing and activation | `plugin init/check/pack/verify/install/list/activate`, immutable digests, member origins, dependency and version binding | [Bundle member binding](../../../../nuo-lib/docs/adr/0036-extension-member-binding.md), [build guide](../../how-to/apps.md#build-and-check) |
| Execution and troubleshooting | Status, latest reports, triggers, dependency diagnostics, per-task and per-cycle deadlines, failure backoff, restart recovery, usage tracking | [Action entry point](../../../src/schedules/extensions.rs), [readiness checks](../../../src/schedules/readiness.rs), [ADR-0042](../../adr/0042-workflow-deadlines-and-recovery.md) |
| Stages 7 and 8 | Create manual plans from paused presets. Declare boolean, integer, text, and record-list fields. CLI and Desktop share defaults, config preview, and confirmation | [Input contract](../../../../nuo-lib/crates/nuo-protocol/src/plugin/inputs.rs), [setup logic](../../../src/schedules/setup.rs), [ADR-0044](../../adr/0044-workflow-setup.md) |
| Stage 9 | Inspect, pause, edit, resume, and archive. Recompute diffs before confirmation, validate ledger identity and real checkpoints, preserve history and spend | [Management logic](../../../src/schedules/management.rs), [ADR-0045](../../adr/0045-workflow-lifecycle.md) |
| Stage 10 | Structured evidence and reports, `EvidenceStatus::Reported` generalization for non-receipt workflows, inductive host attestation across current and prior receipts plus verbatim quotes, `owner_only` visibility isolation; Review v0.3.0 and Scout share the contract | [Report contract](../../../../nuo-lib/crates/nuo-protocol/src/plugin/report.rs), [host attestation](../../../src/workflows/attestation.rs), [ADR-0046](../../adr/0046-workflow-reports-retention-and-export.md) |
| Stage 11 | Hot window (10 cycles) + cold archive (200 cycles, corrupt-row isolation), keys-only O(1) range queries, `--diff` / `--history` / `--export` (with `--verified-only` and explicit truncation markers) | [History and export](../../../src/schedules/history.rs), [cold-archive ledger](../../../src/schedules/ledger/app.rs), [ADR-0046](../../adr/0046-workflow-reports-retention-and-export.md) |
| Stage 12 | Controlled proactive discovery (opt-in `discoverer`, at most one `search_web` followed by `read_url`), generic `Input::List`, online review source promotion with zero-spend suppression, live-session zero-restart `spawn` grant sync | [Proactive discovery ADR](../../adr/0047-proactive-discovery-and-online-review.md), [runtime sync](../../../src/schedules/setup.rs) |

**Permission and upgrade boundaries.** Management, diagnostics, and configuration inputs are restricted to local-owner IPC. Remote callers only see explicitly shared actions. Added delegation grants apply server-wide and sync automatically to loaded hosted sessions; archiving does not revoke grants. Switching workflow revisions still requires pausing and preflighting per [ADR-0043](../../adr/0043-workflow-revision-switches.md) and applying while the server is stopped. Rollbacks retain the latest checkpoint and accumulated spend. Crossing a state version requires a separate migration.

**Platform follow-up.** In the development tree, Stages 10–12, cross-validation of the shared contract across Review v0.3.0 and Scout, and `agent.toml` convergence for standalone Agents are complete. Before release, follow `WORKTREES.md` in order: integrate clean checkouts from `nuo-lib` → `nuo-agent` → the three hosts under `../runnuo-release/`, tag dependency versions, verify offline lockfiles, and run rollback checks. Passing tests in the development tree does not mean the release tree is integrated.

<a id="scout"></a>

## Part 2: Scout engineering progress and follow-up tasks

### 1. Current capabilities

The [Scout 0.4.0 root manifest](../../../../nuo-ext-scout/plugin.toml) uses bundle schema 2. The [workflow manifest](../../../../nuo-ext-scout/workflows/scout/plugin.toml) uses workflow schema 1, ABI 2, and state version 1. These versions evolve independently. The built-in legacy team executor remains maintained, while new scout workloads target the standalone Scout plugin.

1. **Investigation.** The [scout agent](../../../../nuo-ext-scout/agents/scout/agent.toml) binds `read_url` from the Web package and submits investigation batches per source. The host determines concurrency from available slots and budgets. The default agent does not bind `search_web`.
2. **Verification.** [Workflow decisions](../../../../nuo-ext-scout/src/lib.rs) verify read receipts, assigned URLs, verbatim quotes, evidence age, and publishers. Mirrors from the same publisher cannot double-count votes. Verified conclusions require agreement across at least two distinct publishers. Read failures, truncation, quote mismatches, and conflicts are distinguished in diagnostics.
3. **Synthesis and publication.** The [reviewer agent](../../../../nuo-ext-scout/agents/reviewer/agent.toml) only summarizes accepted evidence and holds no tools. Successfully committed structured findings feed into tracking and downstream change subscriptions. Plain text reports never trigger downstream plans automatically.
4. **Continuous tracking.** [Agenda](../../../../nuo-ext-scout/src/agenda.rs), [governance](../../../../nuo-ext-scout/src/governance.rs), and [proposals](../../../../nuo-ext-scout/src/proposals.rs) support question selection, feedback, and information-gap follow-ups. Unapproved suggestions are never dispatched. Discovery mode can nominate sources, which still require human confirmation before joining fixed patrols.

Presets allow editing 1–7 sources, evidence TTL, deferral caps, and the discovery toggle. Each source row includes a unique topic `domain`, a lowercase `publisher`, and a public HTTPS `url`. Page grants are rebuilt completely from the URL column. A single source can be investigated but cannot satisfy two-publisher confirmation on its own. The per-cycle task cap must cover at least the number of sources plus one synthesis task.

### 2. How to reproduce after handoff

In an isolated instance, prepare matching builds of Server and CLI, a saved user session, a working model, and the Web package with a reader backend enabled. Build and install per the [Scout README](../../../../nuo-ext-scout/README.md). Scout's `workflows/scout/app.wasm` is an ignored build artifact and must be rebuilt after copying the source tree. The installable Web directory is `nuo-ext-web/dist/web`.

Install and review Web first, then install the Scout bundle. Inspect the bundle digest under `extensions[]` via `nuo-server plugin list --json`. Activate `agents/scout`, `agents/reviewer`, and `workflows/scout` in order. Use the workflow digest from `bundles[]` when creating a plan. Use the runtime IDs under `manifest.agent_bindings` for delegation grants.

```bash
# REV comes from extensions[]. Run these after installing the bundle and before activating members.
nuo-server plugin activate "$REV" agents scout
nuo-server plugin activate "$REV" agents reviewer
nuo-server plugin activate "$REV" workflows scout
nuo-server plugin list --json

# WORKFLOW_DIGEST comes from bundles[]. THREAD_ID is a saved user session ID.
nuo action --setup
nuo action --setup "$WORKFLOW_DIGEST" survey "$THREAD_ID" --set ttl_secs=7200
# After reviewing pages, grants, task count, and cost, apply using the returned confirmation ID.
nuo action --setup "$WORKFLOW_DIGEST" survey "$THREAD_ID" --set ttl_secs=7200 --apply "$REVIEW_ID"
nuo action --inspect survey
# The next command triggers real model work; confirm model and cost before running.
nuo action survey run first-survey
# Inspect status again, and read the report once the cycle finishes.
nuo action --inspect survey
nuo action survey report
nuo action --manage survey
```

`parent = saved` only confirms that the session exists on disk. Open the parent session and refresh to check live tool and delegation grants. Setup does not dispatch tasks. Run requests execute asynchronously; wait until status shows completion before reading the report. The Desktop entry point is **Server plugins → Set up workflow → Manage**.

- **Scheduled execution.** Pause a private manual plan before it creates a ledger, then use `edit` to set `plan.every_secs` and `plan.max_cost_nano_usd`. It stays paused after editing; confirming `resume` separately may dispatch immediately. Manual cooldowns do not generate scheduled events.
- **History compatibility.** Clock identity cannot be changed directly after the first claim. Scout may reject objectives or sources incompatible with existing evidence. Checkpoint probes only cover the next decision. When a new plan is needed, pause the old plan first and recalculate the remaining budget.
- **Troubleshooting.** `nuo action --manage PLAN` shows reports from up to the last ten cycles along with cumulative usage. `nuo-server schedule show PLAN` inspects `app.state` and `app.charges`. Retained task details are capped. Interrupted and failed runs may still incur charges; `missing_price` or `incomplete` must not be interpreted as zero cost.
- **Legacy system migration.** Keep `team.watch` and the legacy patrol executor. Read the [historical migration and reconciliation record](scout-handoff-2026-12-25.md#retirement-assessment-and-reconciliation) first. The Scout repository provides `snapshot.py`, `migrate.py`, and `reconcile.py`. Legacy auto-approval, parts of dynamic governance, and full evaluation history cannot be mapped losslessly, so the legacy implementation is not being removed yet.

### 3. Verified scope

| Evidence | What it proves | Still to verify |
| --- | --- | --- |
| Stage 9 dev-tree regression (historical baseline) | 561 protocol, 1,668 CLI, 70 Desktop, and 88 targeted Server and plugin-host tests passed, plus one live Desktop IPC and remote-permission pass each for Review and Scout | Superseded by the Stage 12 full-workspace regression and live-environment acceptance below |
| Stage 12 full-workspace closeout regression | `nuo-lib` / `nuo-agent` / `nuo-cli` / `nuo-desktop` / `nuo-server` all passed fmt, clippy `-D warnings`, doc-tests, architecture checks, `dev.py doctor/verify-graph`, all non-ignored tests, **24/24 `schedules::app::` + `schedules::web::` E2E**, `activation.py` / `recovery.py`, `nuo-ext-scout` (27 Rust + 11 Python + `plugin verify` 3/3), `nuo-ext-web` (117+1 Rust + `plugin.py test` + `web_recommendations`), `nuo-ext-review` v0.3.0 (4/4 `plugin verify`), `plugin.py test` on 3 `agent.toml` extensions, and live Wire 50 integration across Desktop / CLI / Node | Clean-checkout integration in release tree `../runnuo-release/` has not been executed yet |
| [Live model and reader trial (historical)](../internals/workflow-reliability-trial-2026-12-25.md) | With two designated articles, a 4,000-token reader cap caused truncation while 8,000 passed both receipts. The successful cycle used 3 tasks, 5 requests, and 8,191 tokens | Superseded by the live-environment acceptance below |
| [Live-environment acceptance trial](../internals/scout-live-trial-2026-12-25.md) | Ran 9 real scenarios on Command Code GOAT (`deepseek/deepseek-v4.1-flash-fast`) + `deepseek-api` rate card + Jina + Exa, and live-verified 3 runtime boundary fixes | 24h+ multi-day scheduled patrols (`every_secs`) and natural long-horizon cold archival remain to be observed during soak use |
| [Information-gap trial](../internals/scout-app-trial-2026-12-25.md) | Raised relevant follow-up questions on designated samples; after simulated approval, preserved prior answers and added new facts | Extended further in Stage 12 by live `scout-discover` online review promotion and zero-spend suppression testing |

Before re-running tests, prepare the local dependency graph per the [local verification guide](local-verification.md) and check the Web and both workflow build artifacts. Run these commands from the workspace root to cover the critical paths in this handoff. Tests run in isolated environments; never write API keys into docs, scripts, or repositories.

```bash
export NUO_TEST_REVIEW_APP="$PWD/nuo-ext-review"
export NUO_TEST_SCOUT_APP="$PWD/nuo-ext-scout"
export NUO_TEST_WEB_PACKAGE="$PWD/nuo-ext-web/dist/web"
(cd nuo-server && cargo nextest run --locked -p nuo-server --run-ignored all \
  -E 'test(schedules::app::) | test(schedules::web::)')
(cd nuo-ext-scout && cargo test --locked && \
  NUO_TEST_SERVER_BIN="$PWD/../nuo-server/target/debug/nuo-server" python3 -B -m unittest -v)
(cd nuo-desktop && python3 ../nuo-server/scripts/check_wire.py \
  --workflow ../nuo-ext-scout/workflows/scout --peer python3 scripts/check_wire.py)
```

Key regressions live in the [Server integration tests](../../../tests/e2e/schedules/app/). `setup.rs` covers grants, sources, and page sync; `readiness.rs` covers dependencies; `management.rs` covers confirmations, scheduling, and ledgers; `revision.rs` covers checkpoints, switches, and rollbacks.

### 4. Follow-up task completion status and acceptance record

All five follow-up tasks have landed and passed both regressions and live-environment acceptance:

| Priority | Work item | Current status | Delivery and acceptance evidence |
| --- | --- | --- | --- |
| P0 · Stage 10 | Structured evidence and reports | **Completed** | Added `StructuredReport`, `Evidence`, `ReceiptStatus`, `owner_only` structured visibility, and `public_view()` in `nuo-protocol` / `nuo-app-sdk`; host `attestation.rs` inductively verifies current and historical receipts plus verbatim quotes; CLI and Desktop render them uniformly while keeping legacy text reports backward compatible |
| P0 · Live acceptance | Verify source independence, reading quality, and cost | **Completed** | See the [live-environment acceptance trial record](../internals/scout-live-trial-2026-12-25.md). Completed 9 real scenarios on Command Code GOAT (`deepseek/deepseek-v4.1-flash-fast`) + `deepseek-api` rate card + Jina Reader + Exa MCP (two-source agreement, unchanged round-2 skipping synthesis, same-publisher mirror, conflicting versions, 404 page, unanswerable anti-hallucination check, $0.000001 budget gate, natural >8k truncation, and controlled proactive discovery with `owner_only` export redaction) |
| P1 · Long-running operation | Diffing, history search, export, and retention policy | **Completed** | See [ADR-0046](../../adr/0046-workflow-reports-retention-and-export.md). Implemented hot window (10 cycles) + cold archive (200 cycles, corrupt-row isolation), `--diff`, `--search`, `--export` (`--verified-only`, redaction, and explicit truncation markers), O(1) range queries, and literal prefix indexing |
| P1 · Scout proactivity | Discovery, nomination, review, and promotion into fixed patrols | **Completed** | See [ADR-0047](../../adr/0047-proactive-discovery-and-online-review.md). Default `scout` remains strictly `read_url`-only; added standalone opt-in `discoverer` (`search_web` ≤ 1 + `read_url` = 1) and `scout-discover` preset; `ManageWorkflow(Edit)` enables in-plan online source promotion, toggling `discover`/`proposals`, editing `rejected`, and zero-spend suppression on no new facts / cooldown / rejected URLs |
| P2 · Legacy retirement | Build migration capability matrix and rollback drill | **Completed (legacy executor retained for now)** | See the [legacy team executor migration capability matrix and retirement assessment](legacy-team-retirement-matrix-2026-12-25.md). `migrate.py --assess` provides the three-tier classifier, drafts are compatible with Stage 10–12 `ManageWorkflow` and activated runtime bindings, and `metered_migration_assess_manage_and_rollback_refusal_drill` proves zero-spend rollback pass (exit 0) and post-spend original-budget reuse refusal (exit 1) |
