# ADR-0036 · Application accounting and owner-approved edits

Proposed 2026-12-25. Extends [ADR-0035](0035-app-change-triggers-and-migration.md).

## Decision

Server meters every child independently. The smallest remaining task,
cycle or lifetime allowance controls admission. Shared limits serialize
batches. A reservation records an incomplete charge before dispatch and
settlement replaces it with observed usage. Retain the latest 128 tasks
and lifetime counters. Charges belong to a schedule and attempt regardless
of whether an application commits its next state. This avoids losing
costs when an application fails or is revoked.

Keep proposal content, review and outcome attribution inside the package.
Scout requests one optional edit with an accepted evidence key in the
reviewer's structured response. The package binds it to the schedule ID,
attempt, evidence, policy and expiry. Acceptance requires the owner to
write the exact desired configuration and name the proposal. The reference
correlates history. It grants no authority. A separate mutable overlay
would let effective policy diverge from the configuration being reviewed.

## Consequences

No new guest ABI, platform ballot API or Scout-specific billing type is
needed. Applications can correlate their own survey records with host
charges by cycle and submission order. A missing guest record leaves
charges unattributed. Never infer zero cost from an absent record.

Legacy team snapshots expose observed spend including archived turns.
A converter can allocate the remaining balance once. Budgets are local
to a schedule. Operators must reconcile all charges before a rollback or
second conversion. Automatic cross-ledger transfers are out of scope.

A reviewed source pool cannot express every legacy membership operation.
Flat questions cannot preserve a legacy split or merge graph. Keep existing
executors for plans that need these semantics and retain their ledgers.

## Rollback check

The legacy team compares the entire policy with the stored policy.
Reducing a configured lifetime limit would conflict with that identity.
Keep the source paused while the replacement runs. The Scout converter
writes a private migration receipt and compares both paused ledgers before
rollback. Any replacement spend under a legacy lifetime limit precludes
reusing the original allowance. Report the signed remaining balance,
including any overshoot. This check does not transfer funds, lock both
ledgers concurrently or change the identity of a running plan.

The isolated test `paused_patrol_migrates_without_inheriting_work_or_rewriting_history`
runs the legacy patrol, converts its live snapshot, starts the empty
replacement, reconciles and then resumes the original before its next due
time. It checks snapshot equality across the transition. It establishes
rollback for a no-work replacement only. Metered cases have separate
converter tests.
