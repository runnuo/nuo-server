# Legacy team executor (`team.watch`) migration capability matrix and retirement assessment · 2026-12-25

After completing Scout Stages 10–12 (structured evidence and provenance, long-running search/diff/archival/redacted export, controlled proactive discovery and online review loop) and live-environment acceptance, this document verifies the migration boundaries, dual-ledger reconciliation, and rollback drill for the built-in legacy executor (`nuo-server/src/schedules/team/` and `nuo-persistence/src/config/schedules.rs`) against the standalone Scout extension, and records an explicit retirement decision.

## 1. Decision summary: current retirement decision

**Decision: Do not remove the built-in `schedules::team` executor yet; provide deterministic migration and a dual-ledger rollback path for fixed-source patrols and static patrols with auditable budgets, and keep running plans that still rely on legacy dynamic governance or evolution semantics on the legacy executor.**

- **Ready to stop creating new plans and migrate gradually**: Plans that only use `team.scouts` + `team.patrol` + `team.watch` (optionally with `cycle_budget_nano_usd`, `total_budget_nano_usd` with a known remaining balance, `tracking`, a static candidate pool, or flat `strategy.milestones`).
- **Blockers requiring retention of the legacy executor**: Plans using `governance.auto_add`, `exploration.share_from`, `patrol.planning` (including `learning`), `agenda` (autonomous multi-probe lifecycle and `auto_start`), `strategy.evolution` (milestone split/merge lineage), custom roles other than `scout`/`reviewer`, source counts outside `2..=7`, or a legacy ledger whose billing state has `incomplete = true`.
- **Prerequisites for full retirement**: Zero active plans with the blockers above in production and local configurations, plus at least one cycle of dual-ledger reconciliation or explicit owner archival confirmation for every migrated plan.

## 2. Capability-by-capability migration matrix

`nuo-ext-scout/migrate.py --assess` implements a deterministic classifier matching the table below, emitting `scout.migration.assessment/1` JSON that assigns each legacy plan to one of three tiers: `direct_fixed_watch`, `snapshot_assisted_with_review`, or `retain_legacy_executor`.

| Dimension | Legacy `schedules.team` field / semantics | Scout Stage 10–12 equivalent | Mapping tier | Migration and risk notes |
| --- | --- | --- | --- | --- |
| Basic scheduling and notifications | `session`, `every_secs`, `max_runs`, `tracking.notify` | Direct mapping to the same fields; new drafts default to `enabled = false` | Lossless | Replacement plans must use a brand-new `id`; the legacy plan remains paused with read-only history |
| Role binding | `role = "reviewer"`, `scouts[].role = "scout"` | Bind activated extension runtime IDs (`nx-*`) via `--scout-agent` / `--reviewer-agent` | Lossless | Custom roles other than `scout`/`reviewer` are classified as **Retain legacy executor** |
| Fixed-watch sources | `team.watch.sources` (`domain`, `url`), `watch.max_deferrals` | `app.pages` + `app.settings.sources` (`domain`, `url`, `publisher`) + `max_deferrals` | Owner review required | The owner must label at least 2 distinct `publisher` values item by item; legacy `watch` has no publisher semantics |
| Patrols without fixed URLs | Only `team.scouts` configured (no `team.watch`) | `migrate.py --snapshot` with `--page` and `--publisher` | Owner review required | The owner explicitly binds public HTTPS pages and publishers; new drafts set `active_domains = []` and do not dispatch automatically |
| Cycle and round budgets | `patrol.recheck_after_secs`, `patrol.cycle_budget_nano_usd` | `settings.ttl_secs`, `app.cycle_budget_nano_usd` | Lossless | Same unit (nano-USD); legacy `runs_per_cycle` maps to `max_tasks` computed from source count plus synthesis |
| Cumulative cost cap | `patrol.total_budget_nano_usd` | `app.max_cost_nano_usd` = `total - legacy_spent` | Complete ledger required | Allowed only when snapshot `committed.usage.incomplete == false` and remaining balance > 0; otherwise classified as **Retain legacy executor** |
| Dynamic patrol interval | `patrol.planning` (`min_interval_secs`, `max_interval_secs`, `learning`) | No equivalent adaptive scheduler (Scout uses fixed `every_secs` + backoff) | **Retain legacy executor** | Must not silently downgrade to a fixed interval, to avoid deviating from frequency and cost expectations |
| Candidate pool (manual) | `governance.candidates` (without `auto_add`) | Added to the inactive source pool via `--page`/`--publisher` (excluded from `active_domains`) | Owner review required | Unmapped candidates are recorded in the migration receipt under `review.omitted_candidates` |
| Auto-add approval | `governance.auto_add` | Scout requires manual promotion via `ManageWorkflow(Edit)` and has no automatic member addition | **Retain legacy executor** | Violates the manual promotion boundary; automatic migration is rejected |
| Cross-plan shared discoveries | `exploration.share_from` | Only single-plan `scout-discover` and same-session `on_change` subscriptions are supported | **Retain legacy executor** | Shared cross-plan pools of verified discoveries have not been migrated to the extension |
| Exploration mode | `exploration.idle_cycles` / `publish_verified` (without `share_from`) | Explicit `scout-discover` extension preset + `discover = true` + `max_idle_discovery_cycles` | Owner review required | Requires re-authorizing `discoverer` (`search_web` + `read_url`); defaults to `discover = false` |
| Autonomous probe agenda | `agenda` (`auto_start`, `max_probes`, `lifetime_cycles`) | Scout `milestones` require explicit owner `approved = true` and an absolute `through_cycle` | **Retain legacy executor** | Autonomous multi-probe quotas and `auto_start` semantics cannot be converted losslessly |
| Flat milestones | `strategy.milestones` (≤ 8 items, without `evolution`) | `settings.milestones` (all reset to `approved = false` with remapped end cycles) | Owner review required | Must be re-approved by the owner before dispatch, and legacy domain bindings are not inherited |
| Milestone evolution lineage | `strategy.evolution` (`max_changes`, split/merge history) | No migration for lineage evolution or legacy evaluation references | **Retain legacy executor** | Split/merge lineage and full evaluation history cannot be converted losslessly |
| Historical decisions and evidence | Legacy `decisions`, run history, evaluation records | Archive the legacy plan snapshot; start the new plan from a clean ledger | Archived read-only | `migrate.py --snapshot` never replays legacy decisions; the receipt records `archived_decisions` for auditing |
| Online lifecycle management | Manual editing of `server.toml` | Generated drafts populate `discover = false`, `proposals = false`, `rejected = []` | Lossless | Generated paused drafts work directly with Stage 10–12 `nuo action --manage` inspection and editing |

## 3. Migration, dual-ledger reconciliation, and rollback drill procedure

1. **Pre-stop assessment**: Run the tier check against the target legacy plan:
   ```bash
   python3 -B nuo-ext-scout/migrate.py "$SERVER_TOML" "$OLD_ID" --assess
   ```
   If the output reports `tier = "retain_legacy_executor"`, stop the migration and continue using the legacy executor.
2. **Pause and freeze a snapshot**: Set `enabled = false` on the legacy plan, wait for it to settle completely (`active == null`), and capture a private snapshot:
   ```bash
   python3 -B nuo-ext-scout/snapshot.py capture "$OLD_ID" before.json --server nuo-server
   ```
3. **Generate a paused replacement draft and migration receipt**: Use `plugin list --json` to obtain the activated `scout` workflow digest and the `nx-scout-*` / `nx-reviewer-*` runtime IDs:
   ```bash
   python3 -B nuo-ext-scout/migrate.py "$SERVER_TOML" "$OLD_ID" "$NEW_ID" \
     "$WORKFLOW_DIGEST" "$OBJECTIVE" \
     --snapshot before.json --receipt migration.json \
     --scout-agent "$SCOUT_RT_ID" --reviewer-agent "$REVIEWER_RT_ID" \
     --page one=https://... --publisher one=pub-a \
     --page two=https://... --publisher two=pub-b \
     --server nuo-server
   ```
   Append the output to `server.toml` (keeping `enabled = false` and `active_domains = []`), inspect the `review` delta fields in the receipt, and verify the form and dependency readiness with `nuo action --manage "$NEW_ID"`.
4. **Dual-ledger reconciliation and rollback gate**: Before attempting to restore the legacy plan, pause the replacement plan and run reconciliation:
   ```bash
   python3 -B nuo-ext-scout/reconcile.py before.json migration.json --server nuo-server
   ```
   - **Exit code `0` (`original_budget_reusable = true`)**: The old snapshot hash, replacement identity fingerprint, and both ledgers match, and replacement spend is 0 (or the legacy plan has no cumulative cap); restoring the legacy plan is safe.
   - **Exit code `1` (`original_budget_reusable = false`)**: The legacy plan configures `total_budget_nano_usd` and the replacement plan has incurred real spend (`replacement_cost_nano_usd > 0`) or the combined balance is exhausted. **Never re-enable the legacy plan** (the legacy plan's policy is bound to its ledger identity and its cumulative cap cannot be reduced in place); keep both plans paused and create a new plan sized to `balance_nano_usd`.
   - **Exit code `2`**: The ledger is incomplete (`incomplete = true`), revision or identity drifted, or either ledger changed during reconciliation; keep both plans paused.

## 4. Automated drill evidence

| Regression case | Location | What it verifies |
| --- | --- | --- |
| `paused_patrol_migrates_without_inheriting_work_or_rewriting_history` | `nuo-server/tests/e2e/schedules/app.rs` | Legacy patrol run → pause and snapshot → generate draft → empty-member dry run (0 spend) → `reconcile.py` returns 0 → restoring the legacy plan leaves the legacy snapshot identical |
| `metered_migration_assess_manage_and_rollback_refusal_drill` | `nuo-server/tests/e2e/schedules/app/migration.rs` | Under a real priced route, verifies three-tier `--assess` classification, activated `nx-*` bindings, `ManageWorkflow` inspection and edit compatibility, zero-spend reconciliation pass (exit 0), rollback refusal after real replacement `cost_nano_usd > 0` (exit 1, `original_budget_reusable = false`), and byte-identical legacy snapshot preservation |
| `test_migrate.py` (11 unit tests) | `nuo-ext-scout/test_migrate.py` | Covers three-tier `assess` classification, budget deduction, unapproved milestone remapping, activated bindings, `discover`/`proposals`/`rejected` input emission, and `reconcile.py` boundaries and tamper detection |
