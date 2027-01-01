# Scout development handoff · 2026-12-25

> For current status, read the [Plugin ecosystem and Scout engineering handoff](plugin-ecosystem-and-scout-handoff-2026-12-25.md) first. This document preserves earlier design notes, migration records, trials, and recovery points. The branch sync status, old commits, and historical verification numbers below correspond only to their recording points and must not be used to overwrite the current worktree.

## Creating a plan from an installed preset

Locally, the CLI uses `nuo action --setup` to choose a workflow digest. Desktop opens **Set up workflow** under **Server plugins** using the current saved user session. Both clients share the [setup flow](../../how-to/apps.md#create-a-manual-workflow-from-an-installed-preset). The newer Scout declares sources, evidence TTL, deferral limits, and auto-discovery under `inputs` in the workflow manifest. Older installations must install and activate the newer workflow before the form appears. The CLI updates settings via repeated `--set KEY=VALUE` flags, and Desktop renders the same fields automatically. Server generates page grants from the source URLs. When adding sources, review `plan.max_tasks` at the same time: allocate at least one investigation per source plus one synthesis task. Cooldowns only throttle manual triggers. See [ADR-0044](../../adr/0044-workflow-setup.md) for the design rationale.

Added Agent delegation grants apply to the entire server. Trigger the first run separately after setup.

The regression entry point is `tests/e2e/schedules/app/setup.rs`, covering the real Scout bundle, Web grant revocation, retention of default permissions, and manual Review triggers. Models use a local mock service. Web reader backends, live sources, and model billing still require independent verification.

## Runtime management

Run `nuo action --manage PLAN` locally, or open **Manage** in Desktop. Pause, edit, resume, and archive all preview changes first and require separate confirmation. Recheck page grants after editing sources. Once checkpoints exist, Scout may reject changes to sources, objectives, or discovery policy; create a new plan when rejected. Plans that already have a ledger cannot change clock identity directly.

Private manual plans that have not yet run can be paused to set `plan.every_secs` and `plan.max_cost_nano_usd`. Resuming may incur charges immediately. Archiving preserves existing ledgers and server-level grants and lets you query up to the last ten reports under the original ID. See [ADR-0045](../../adr/0045-workflow-lifecycle.md) and the [management guide](../../how-to/apps.md#manage-a-workflow).

## Pre-start readiness checks

Run `nuo action --inspect PLAN --json` locally and read `runtime.readiness`. Desktop displays the same checks after refreshing **Server plugins**. Remote catalogs omit runtime summaries. If a plan is missing, check the installed workflow digest and state version first.

`parent = saved` only indicates that the parent session is saved on disk. Open the parent session and refresh to verify live delegation grants and tool availability. When checking Scout, confirm that the Web package provides a compatible `read_url`, that a reader backend is enabled, and that the parent session permits the tool. `default_route` only describes the local default model configuration and cannot verify quotas or online reachability. Readiness inspection never dispatches tasks.

The regression entry point is `tests/e2e/schedules/app/readiness.rs`, which depends on `NUO_TEST_SCOUT_APP` and `NUO_TEST_WEB_PACKAGE`. See the [operations guide](../../how-to/apps.md#check-a-workflow-before-enabling-it) for each check item and remediation guidance.

## Runtime reliability

[ADR-0042](../../adr/0042-workflow-deadlines-and-recovery.md) documents cycle deadlines and failure backoff. The Scout example caps single tasks at 90 seconds and full cycles at 180 seconds, starting consecutive-failure backoff at 600 seconds. Restarts do not replay already-claimed tasks. Inspect `backoff_until`, `app.charges`, and the workflow report in `nuo-server schedule show ID` to determine next eligible run time, task outcomes, and evidence usability.

The [live model verification record](../internals/workflow-reliability-trial-2026-12-25.md) includes controlled Review and Scout trials. Web reading is disabled by default. After selecting a backend, if a long article is truncated, the host records `read_status = "truncated"`. After assessing cost, Web's `reader.max_tokens` can be raised from the default 4000 to 8000. The test connection had no USD pricing; when `missing_price` is true, ledger amounts must not be interpreted as free. Next, verify a model route with trusted pricing before evaluating long-term operating cost.

## Bundle activation and rollback

Install Web first, then activate the two Agents and workflow per the Scout README. Inspect `entries[].origin` and `bundles[].manifest.agent_bindings` via `plugin list --json`. Authorize using the runtime IDs from the draft. Existing plans keep their original bindings. Use a separate plan ID when trying a new revision, and pause the new plan before rolling back. The test entry point is `check_activation.py` in the Scout repository. See `nuo-lib`'s ADR-0036 for design rationale.

For in-place upgrades of an existing plan, see [ADR-0043](../../adr/0043-workflow-revision-switches.md) and the [switch guide](../../how-to/apps.md#switch-versions-and-roll-back). Use workflow digests, keep both versions of workflows and Agents installed, and pre-authorize the new runtime IDs as needed. Pause the plan, run `nuo-server plugin switch PLAN OLD NEW` to preflight, and stop the server before applying with `--apply`. Switching back carries forward the latest state and preserves spend records and costs. Crossing a state version requires a new plan. Regression tests live in `tests/e2e/schedules/app/revision.rs`.

## Agent definitions and orchestration strategies

New packages use `agents/<id>/agent.toml`, while older packages keep their original paths and digests. Scout's scout and reviewer agents must be installed and authorized separately. Definition templates, runtime instances, and delegation relationships are decoupled. Server retains legacy storage fields for older plans and trust records. New plans accept the `agent` field, while exported compatibility formats still write `role`.

[ADR-0041](../../adr/0041-orchestration-strategies.md) documents the execution boundaries for sequential, parallel, and WASM decisions. Scout continues to use WASM for evidence verification and change handling; the generic parallel strategy does not enforce those domain checks. Developers can run `nuo-server plugin tools ../extensions read_url` to locate tool providers.

## Three-host plugin handoff

Scout and Review build independently in the sibling `nuo-ext-scout/` and `nuo-ext-review/` repositories. See the [app plugin guide](../../how-to/apps.md) and [ADR-0037](../../adr/0037-plugin-contributions.md) through [ADR-0040](../../adr/0040-hosted-orchestration.md). The bundle specification is in `nuo-lib/docs/reference/plugin-bundle-v1.md`. Server manages versions and authorization; CLI `nuo action list` and Desktop **Server plugins** read the same server catalog. Legacy `app.toml` plans keep using their original digests. Preserve old packages and ledgers before migrating, and review role and remote grants separately.

## App plugin milestone updates

For new patrols, start with the [app plugin guide](../../how-to/apps.md), [ADR-0032](../../adr/0032-agent-and-app-boundaries.md), and [ADR-0034](../../adr/0034-app-batches-and-publication.md). Roles are templates; runtime instances, sessions, and tasks have distinct identities. ACP messages and the app ABI are defined in `nuo-lib/docs/reference/acp-v1.md` and `nuo-lib/docs/reference/app-v2.md`. The development workspace also requires standalone `nuo-ext-scout` and `nuo-ext-review`. Installing an app never enables a plan or grants new permissions.

The [source nomination policy](../../adr/0033-source-nominations.md) has landed in the Scout app. Candidates are stored in `app.state.candidates` under `schedule show ID`. Designated pages and temporary nominations are handled separately. The host checks unique, complete read receipts and verbatim quotes; the plugin checks agreement using configured publishers and fact keys. Only sources written by the user into a new plan enter long-term comparison. Rejected URLs go into `settings.rejected`. A [two-site trial](../internals/scout-app-trial-2026-12-25.md) confirmed an existing version number, while the second site added no new facts and could not prove independent reporting. Manual admission remains enforced.

Legacy team plans and ledgers retain their original semantics. Standard fixed patrols can emit a paused draft with `nuo-ext-scout/migrate.py`. ABI 2 adds batched dispatch and structured findings, used by both Scout and Review. Server dispatches batches according to free slots and delivers results in request order. When a cumulative cost cap is configured, tasks settle one by one. Apps with tracking enabled can use the existing inbox, confirmation, and change subscription machinery. Reports and internal state are never converted into findings automatically. Single-task ABI 1 apps remain supported.

In the new Scout, `settings.milestones` lets users specify questions, approvals, weights, and absolute end cycles. `settings.feedback` binds evaluations to fact keys and exact quotes within the same plan. Each cycle selects one approved question and checks all designated sources in parallel.

## Change subscriptions and rollback-safe migration

See [ADR-0035](../../adr/0035-app-change-triggers-and-migration.md). ABI 2 apps set `change_keys = true` to receive change keys from tracked plans in the same session. The host verifies origin, grants, and spend progress. Scout only re-checks questions that remain approved, unexpired, and key-matched. Within the app, members can be chosen explicitly, questions that failed in the previous cycle are deprioritized, and the latest eight policy revisions can be evaluated.

Pause plans with existing ledgers and wait for them to settle. Check effective policy and pending decisions with `nuo-server schedule snapshot ID`. Follow `nuo-ext-scout/README.md` to capture a private snapshot with `snapshot.py` and generate a paused draft plus private migration receipt with `migrate.py --snapshot`. In the new plan, reselect members, review sources, and approve questions. Keep the original plan paused; before rolling back, pause the new plan, capture a snapshot of the new ledger, and re-verify the old snapshot. Snapshots cannot be used to rebuild the database.

## Proposals, approval, and usage attribution

[ADR-0036](../../adr/0036-app-accounting-and-proposals.md) documents host and plugin responsibilities. The host enforces per-task, per-cycle, and cumulative plan limits and retains usage for the last 128 tasks. Scout 0.3 can optionally enable `proposals`. Based on verified facts, the reviewer suggests one member adjustment, a new question, a priority change, or retiring a question. Users confirm via exact configuration edits and a proposal reference. Evaluating that revision requires specifying both the effective cycle and the reference. Older manual-only revisions continue to be evaluated by cycle.

When cross-checking `app.state.surveys` against `app.charges`, align entries by dispatch order within the same cycle. Interrupted cycles where the app did not commit a survey record can still incur costs. The migration tool allocates only the known remaining balance of the legacy cumulative cap. Before rolling back, deduct any spend from the new plan separately; the legacy ledger is never updated automatically.

Keep the legacy team executor. Dynamic member additions outside the candidate pool, automatic approvals, question splits and merges, and full histories of legacy evaluation references still cannot be converted losslessly. Existing plans continue to run on the original engine.

## Retirement assessment and reconciliation

End-to-end verification covers legacy patrol execution, pausing and snapshotting, generating a new draft, empty-member dry runs, dual-ledger reconciliation, and restoring the original plan. E2E tests use an isolated instance and mock models; the old snapshot is identical before and after restoration. The migration receipt's `review` lists legacy policy differences, unmapped candidates, legacy question domains, and archived decision categories. Governance candidates enter the new source pool only when given a designated page and publisher, and remain inactive by default. Legacy auto-approvals are not inherited.

Use `python3 reconcile.py <old-snapshot> <migration-receipt>` to compare two paused plans. A legacy team's full policy is bound to its ledger, so its cumulative cap cannot be modified in place. If the original plan has a cumulative limit and the replacement plan has already incurred spend, reconciliation returns 1, preserving both ledgers and blocking restoration. Validation failure returns 2. Returning 0 only proves that this pair of plans passed spend verification. See [ADR-0036](../../adr/0036-app-accounting-and-proposals.md).

## Scout 0.4 information-gap experiment

The [live review control experiment](../internals/scout-app-trial-2026-12-25.md) used the same compiler-version facts. Both reviews asking only for the version raised no follow-up question, while both reviews also asking for the language edition raised a relevant follow-up. The first follow-up missed a required field, so output constraints were tightened. On rerun, after simulated approval, `2024` was extracted from two preselected page excerpts while the prior answer `1.85.0` remained intact. Nine calls reported 6,634 tokens in total. Both samples and evidence excerpts were supplied by the experiment, so this does not prove autonomous source discovery.

The plugin's review prompt now includes the objective and still-valid historical answers. Failed refreshes invalidate the corresponding answer. Unapproved questions are never dispatched. Adding new facts after approval while retaining old answers is regression-tested offline by `nuo-ext-scout/test_host.py`. The next step is to evaluate diverse objectives and counterexamples using real host read receipts without pre-cropping page content around the answer. Keep human approval and the legacy executor in place.

## Historical recovery point

The sections below record the Stage 17 recovery point and compatibility requirements; these older commits are not the current release baseline for the development workspace.

### Stage verification and release boundary

In this run, Server passed all 1,250 tests, excluding two helper entry points launched by parent tests. Scout passed 10 Rust tests and 2 Python tests, and Review passed 1 Rust test. An isolated host used compiled WASM and mock receipts to verify approvals, two-source investigation, synthesis, publication, and dispute re-checks. No paid models were called in this pass. The preceding stage also verified 276 Agent library tests and 551 shared protocol tests. See the [app plugin guide](../../how-to/apps.md) for standalone build and re-test commands. Local dependencies are provided by `.cargo/local.toml.example`. Published remote versions do not contain the newly added interfaces; before releasing, publish the shared library containing the SDK and ACP first, then update Agent and Server dependency versions and release lockfiles. Do not commit local Netune overrides or development lockfiles.

## Resuming development from a clean worktree

Run the following commands from the `runnuo/` directory containing the repositories. Check branches and uncommitted changes first. The development directory is `runnuo/`, and the release directory is the sibling `runnuo-release/` with the same app names. At handoff, all three apps had `local` synced with their respective `main`. If newer work exists, preserve it and do not overwrite it with handoff commits.

```sh
for app in nuo-cli nuo-server nuo-desktop; do
  git -C "$app" worktree list
  git -C "$app" status --short --branch
done
```

Clean checkouts of the app repositories use release lockfiles. Local development requires sibling checkouts of `nuo-lib`, `nuo-agent`, and the Web plugin source. Restore local dependencies for CLI and Server first, then run targeted tests. Only run the same setup and doctor steps for `nuo-desktop` when touching Desktop, and ensure the Optics repository exists in the parent directory.

```sh
set -e
for app in nuo-cli nuo-server; do
  (cd "$app" && python3 scripts/dev.py setup && python3 scripts/dev.py doctor)
done
(cd nuo-agent && cargo test --locked -p nuo-agent --lib -- interop::spawn::)
(cd nuo-server && cargo test --locked -p nuo-server --lib schedules::team::)
(cd nuo-server && python3 scripts/check_architecture.py && cargo fmt --all --check)
```

- `setup` generates or checks the local `.cargo/config.toml`, adjusts Netune versions, and rebuilds the local lockfile. At handoff, the release graph used v0.1.4 and local development used v0.2.1. Server's `netune-egress` must be adjusted in sync. Desktop may also update local Optics.
- Inspect `git diff -- Cargo.toml Cargo.lock` and keep local version pins and lockfiles unstaged. Review genuine dependency changes line by line before committing. Each app's verification logic lives in its `scripts/dev.py`.
- The local Agent checkout already has an ignored `.cargo/config.toml`. On a new machine, compare against `nuo-agent/.cargo/local-siblings.toml` to confirm it points to local `nuo-lib`, and keep existing configuration intact.
- This sync verified both release and local dependency graphs for the three apps. **Compiling the latest code against published release tag combinations has not been verified yet.** Apps still reference v0.0.2 of the shared library and Agent. Before releasing, verify whether those versions contain the required interfaces, then follow the [release guide](release-and-versioning.md) for dependency bumps and full builds. See [local verification](local-verification.md) for the full test environment.

## Where to read the code

| Question | Entry points and boundaries |
| --- | --- |
| How roles, spawning, and communication stay separated | `nuo-lib/crates/nuo-protocol/src/{agent_role,spawn}.rs` define the contracts. Agent's `crates/nuo-agent/src/interop/spawn/` runs child tasks. Roles define capabilities, the host grants spawn permission separately, and one role can be instantiated multiple times. |
| How multiple sessions coordinate | Server's `src/acp/routing/` and `src/coordination/` coordinate existing sessions. Spawning a child task does not automatically register a peer endpoint. See the [collaboration guide](../../how-to/agent-collaboration.md) for directed delegation, two-way collaboration, shared boards, pipelines, and bidding. |
| When scouts are dispatched | `crates/nuo-persistence/src/config/schedules.rs` validates policies, `src/schedules/ledger.rs` stores due times and execution records, `src/schedules/team/worker.rs` dispatches runs, and `src/hosting/registry/scheduled.rs` re-checks sessions and grants. |
| How the next cycle is decided | `planning.rs`, `exploration.rs`, `agenda.rs`, `strategy.rs`, `evolution.rs`, and `evaluation.rs` under `src/schedules/team/` handle planning, exploration, questions, milestones, revisions, and evaluation. Read the [existing exploration guide](../../how-to/scout-exploration.md) before designing new source lifecycles. |
| How page changes are detected | `team/watch.rs` stores check state. Agent's `interop/spawn/run/scheduled.rs` hashes the actual article returned by the tool. Fetching and content extraction live in `nuo-ext-web/src/reader/`. |
| What remains visible after a report failure | `team/fallback.rs`, `team/patrol.rs`, and `src/schedules/view.rs` build and render evidence accepted at settlement. Check `team.completion.fallback`; failures remain recorded as `report_failed`. |

See ADRs 0016–0031 in the [ADR index](../../adr/README.md) for design background. Fixed-source watching in [ADR-0031](../../adr/0031-scout-source-watch.md) is implemented, though its document status remains Proposed.

## Behaviors subsequent changes must preserve

1. `team.watch` is off by default. When enabled, members are fixed and each domain specifies a distinct public HTTPS page. It cannot be enabled together with member governance or `exploration.share_from`. Use a new plan ID whenever the source set, ordering, or deferral cap changes. This setting only governs automatic checks; tool access remains controlled by grants.
2. Baselines come from the single matching complete `read_url` result in that investigation cycle. Citations written by the model cannot establish a baseline. Deferral is allowed only when every page digest matches and no pending work exists. Any page change, read failure, interrupted check, dispute, expiring evidence, or deferral cap hit must trigger a full re-investigation.
3. Deferral must never consume model task slots, refresh evidence timestamps, republish findings, or confirm user decisions early. Persist `checking` before comparing, and re-check feedback and expiry after network requests finish. On restart, an unfinished check goes directly into a full investigation.
4. Preserve failed status when synthesis fails. Fallback receipts show at most 12 entries and 12 KiB, prioritizing independently cross-checked evidence. Never propagate fallback receipts as model reports, proposals, or new findings. If an upstream model hits its output limit while still emitting valid JSON, the host may be unable to detect missing content.

## Verification baseline and limitations

Before merging Stage 17, the Server workspace passed 1,245 tests, with two additional subprocess entry points invoked by parent tests. Targeted Agent spawn tests passed 50 cases. Dependency restoration and file consistency were checked after merging, without re-running the full suite.

The [fixed-source field trial](../internals/scout-watch-trial-2026-12-25.md) used `deepseek/deepseek-v4.1-flash-fast` via Command Code. Two scouts each read one Rust documentation page from the same publisher. The first cycle used 9,218 tokens; the second due check read only the two pages with zero model usage; the third due check forced a refresh using 9,931 tokens. Across both cycles, 10 model requests and 19,149 tokens were consumed without republishing old findings. Pricing data was incomplete, so this sample cannot extrapolate long-term savings ratios. Both syntheses succeeded; failure paths are covered by automated tests.

To reproduce, use the [paused example](../../examples/scouts/watch-trial.toml) and the [walkthrough](../../how-to/scout-watch.md) in a disposable instance with credentials and a budget configured. Temporary adapters and raw snapshots from the previous run were cleaned up. Never commit secrets, session snapshots, or raw responses to the repository. Save one snapshot per settled cycle and pass them in order to `tests/scout_trial.py`; deferrals still belong to the preceding cycle. Also see the [strategy field trial](../internals/scout-strategy-trial-2026-12-25.md) for notes on open-ended exploration, page truncation, and report failures.

## Acceptance criteria proposed in Stage 17 (historical record)

First record candidate sources during normal patrols by reusing existing investigation results and tool receipts. The first version is strictly for user review and must not automatically expand access grants or rewrite existing plans. Whenever new persistent state is required, define its relationship to findings, citations, and user decisions before writing an ADR.

- Record each candidate's domain, canonical URL, discovery basis, latest verification timestamp, and supported facts. Distinguish multi-page citations from the same publisher from independent sources, and retain rejection and expiry reasons.
- Verify same-page deduplication, cross-source verification, broken pages, grant revocation, restarts, and budget exhaustion on fixed samples. Unapproved candidates must never alter fixed-watch baselines or trigger additional ongoing reads.
- Run another budget-capped multi-publisher trial tracking candidate count, independent verification pass count, new facts, false positives, web read count, and model usage. Confirm that added sources contribute verifiable new information before deciding whether to admit them automatically.

## Handoff commits and recovery points

Below is the local code baseline before writing this handoff document (unpushed). Short hashes are valid only inside their respective repositories.

| Repository | Synced code | Pre-merge `main` | Pre-merge `local` |
| --- | --- | --- | --- |
| nuo-server | `b3040d9` | `14879f5` | `3a92b84` |
| nuo-cli | `4408c33` | `02fa800` | `7305412` |
| nuo-desktop | `55d8860` | `3ed2fcb` | `40c148b` |

Shared dependencies were `nuo-lib@699d492`, `nuo-agent@bf1ccea`, and `extensions/nuo-ext-web@b07d90f`. Each of the three apps retains local refs `refs/backup/pre-squash-20261225/{main,local,workspace}`, where `workspace` captures the local dependency pins and lockfile at that point. These refs are not transferred by normal clones. Inspect the diff first if you need to recover anything.

```sh
git -C nuo-server for-each-ref refs/backup/pre-squash-20261225/
git -C nuo-server diff --stat refs/backup/pre-squash-20261225/workspace b3040d9
```
