# ADR-0046 Structured workflow reports, host attestation, tiered retention, and filtered export

Accepted 2026-12-25 (hardened 2026-12-25)

## Context

Stages 1–9 delivered durable schedules, bounded `app.state`, a 10-run hot
`Record.history` window, and plain-text reports. For long-running research
workflows such as Scout to run reliably at industrial quality, the platform
must solve four foundational requirements without leaking plugin-specific rules
into the host:

1. **End-to-end verifiable evidence**: A user must be able to trace every
   conclusion back to its cycle, sources, publishers, verbatim quotes,
   host-observed read receipt status/digest, and observation timestamps even
   after later cycles overwrite `app.state` — and an untrusted WASM guest must
   never be able to forge a read receipt, spoof a historical `evidence_cycle`,
   or claim `quote_verified = true` for unattested text.
2. **Bounded, scalable two-tier retention**: History beyond the 10-run hot
   window must survive atomically in a bounded cold archive without forcing hot
   control-plane paths (`ManageWorkflow(View)`, commit pruning, targeted diff,
   or single-cycle export) to read or deserialize the entire cold archive, and
   without letting a single damaged cold-archive row lock out live management.
3. **Structural visibility boundary**: Owner-private items (unapproved
   discovery nominations, private owner feedback, pending governance proposals)
   must be structurally distinguished from public evidence without hardcoding
   plugin-specific magic strings in `nuo-protocol`, and filtered consistently
   on both remote shared `Operation::Report` views and shareable exports.
4. **Control-plane surface restraint**: Future online governance and proposal
   workflows must fit within existing two-phase confirmation verbs rather than
   proliferating top-level CLI flags or Wire `ControlRequest` variants.

## Decision

### 1. Opt-in receipt diagnostics and inductive host attestation

- A WASM workflow declares `orchestration.receipt_diagnostics = true` to
  receive host-attested `read_status` and `observed_at` (Unix seconds) on each
  ABI 2 `Receipt`. Older strict ABI 2 guests omit the flag and keep their exact
  original receipt shape.
- Any ABI 2 guest may attach an optional bounded `structured_report` (version 1,
  at most 24 KiB) to `Action::Commit` alongside the plain-text `report` string.
  `summary` is public-facing; plugins must never write private prompts,
  unapproved nominations, or secrets into `summary`.
- Before committing state or findings, the host (`workflows/attestation.rs`, shared with `schedules/app.rs`)
  enforces bounds, URL normalization, digest format, cycle equality, that
  failed cycles never claim `verified` or `reported` conclusions, and **inductive
  host attestation** for every `Confirmed` evidence record and every
  `quote_verified = true` claim:
  - **Receipt-backed facts (`verified`) vs non-receipt workflow verdicts (`reported`)**:
    `verified` strictly requires non-empty host-attested `Confirmed` receipts
    and is the sole status kept by `verified_only` exports. Non-web workflows
    such as `Review` (which inspect local context without `read_url` receipts)
    emit `reported` for completed verdicts (requiring a non-empty `value`,
    rendered under a `completed` header badge rather than `verified`) and
    `conflict` for vetoes, without weakening `verified` attestation or
    `verified_only` export guarantees.
  - **Current cycle (`evidence_cycle == event.cycle`)**: `(url, receipt_digest)`
    must match an `Observation` recorded by the host in `event.results`, and
    `quote_verified = true` requires `quote` to match a verbatim string value
    extracted from `Receipt.answer` for a field listed in `obs.quoted_fields`
    (so model-free `Pending::Read` receipts or unverified quotes cannot claim
    `quote_verified = true`).
  - **Historical / deferred cycle (`evidence_cycle < event.cycle`)**:
    `(evidence_cycle, url, receipt_digest)` (and, when `quote_verified = true`,
    the exact `quote`) must match an already host-committed `Confirmed` record
    from `Record.history` or — only when older than the hot window — an $O(1)$
    point lookup of `schedule:archive:v1:<id>:<evidence_cycle:020>`.

### 2. Structural `owner_only` visibility across remote views and exports

- `EvidenceRecord`, `Conclusion`, and `ReportDiagnostic` carry an optional
  boolean `owner_only` (default `false`, omitted on the wire when `false`).
  `nuo-protocol` contains zero plugin-specific magic reason strings.
- `WorkflowReport::public_view()` strips all `owner_only` conclusions, evidence
  records, and diagnostics — and drops any `verified` conclusion left without
  public backing receipts so `validate()` invariants always hold after
  projection.
- Remote callers invoking a shared `Operation::Report` action receive
  `structured.public_view().to_ui_view(...)`; local owners receive the full
  `structured.to_ui_view(...)`. Legacy or minimal workflows that omit
  `structured_report` continue to render via `text_view()`.

### 3. Two-tier hot/cold retention with keys-only indexing and fault isolation

- Keep `Record.history` bounded to `HISTORY = 10` entries in `schedule:v1:<id>`
  so hot CAS updates stay small and predictable.
- When committing a new run evicts entries past `HISTORY`, persist evicted
  `ArchivedReport` records under `schedule:archive:v1:<id>:<attempt:020>` and
  prune oldest archive entries beyond `ARCHIVE_LIMIT = 200` inside the **same**
  SQLite transaction (`compare_exchange_kv_with_archive`). A CAS mismatch rolls
  back all archive writes and prunes.
- All prefix key scans in `nuo-persistence` use literal, case-sensitive primary
  key B-tree seeks (`kv_keys_with_prefix`, avoiding SQL `LIKE` wildcards and
  reading zero value bytes):
  - Commit pruning uses keys-only scans.
  - `ManageWorkflow(View)` computes retention counts/ranges via keys-only scans
    and computes `latest_diff` hot-first (0 cold value reads whenever the hot
    window has at least two structured runs).
  - Targeted `Diff(from, to)`, `Export(cycle)`, and bounded `Search` read only
    the exact required cold archive keys.
- **Cold-tier fault isolation**: Damaged cold archive keys or JSON payloads are
  skipped during `ManageWorkflow(View)` and `Search`, counted in
  `HistoryRetention.corrupt_archived_count`, and surfaced via management
  notices so cold corruption never locks the owner out of managing a live plan.
  Explicitly targeting a damaged archived cycle (`Diff(from, to)` or
  `Export(cycle)`) fails loudly rather than fabricating data.

### 4. Owner-only history query, deterministic diff, export contract, and surface restraint

- Restrict `ControlRequest::QueryWorkflowHistory` (`search`, `diff`, `export`)
  strictly to local owner IPC (`Access::Owner`), matching `ManageWorkflow` and
  `SetupWorkflow`. Remote connections are refused with `owner_ipc_required`.
- `WorkflowReport::diff(older, newer)` deterministically classifies `added`,
  `changed`, `removed`, and `status_changed` conclusions across any two retained
  hot or archived cycles, rendered identically as text, Markdown, and `UiView`.
- `export` (Markdown or JSON) constructs output solely from validated,
  sanitized structured reports (`sanitized_for_export(verified_only)`) and
  diffs. It supports `verified_only: true` (omitting non-`verified` conclusions,
  diagnostics, and cycles with no verified public facts), explicitly flags
  range capping via `WorkflowExport.truncated`, and records redacted categories
  (`session_id`, `credentials`, `usage_and_cost`, `internal_state`,
  `owner_only_entries`, `raw_text_reports`, plus `unverified_entries` when
  `verified_only` is enabled).
- **Surface restraint guardrail**: Future online governance, discovery
  nomination review, and proposal approval workflows must reuse the existing
  two-phase `ManageWorkflow` (`nuo action --manage PLAN ...`) preview/confirm
  flow rather than adding new top-level `nuo action` flags or new
  `ControlRequest` verbs.

## Verification

- `nuo-lib`: unit tests cover `WorkflowReport` validation, `owner_only` /
  `verified_only` visibility projections preserving `validate()`, `diff`
  transitions, `UiView` bounds, and `HistoryQuery` / `WorkflowExport` strict
  serde rules.
- `nuo-persistence`: unit tests verify literal case-sensitive B-tree
  `kv_keys_with_prefix` / `list_kv_keys_with_prefix`, atomic CAS + cold archive
  write/prune, and rollback on CAS mismatch.
- `nuo-server`: unit tests verify inductive host attestation (blocking forged
  digests, unattested `quote_verified` on `Pending::Read` or mutated quotes,
  and spoofed historical `evidence_cycle`), counting-store I/O bounds (0 cold
  value reads on `Manage(View)`, 1 read on cross-tier `Diff` / single-cycle
  `Export`), corrupt cold-row isolation, `verified_only` export, and export
  `truncated` signaling; E2E suites verify multi-cycle Scout runs, CLI
  `--manage` / `--history` / `--diff` / `--export --verified-only`, Review
  plain-text compatibility, and remote redaction / `owner_ipc_required`.
- `nuo-desktop`: unit tests and live Wire tests verify local-only gating,
  remote `owner_ipc_required` refusal, loaded-range + verified-only export UI,
  and headless `optics_ui` rendering.
