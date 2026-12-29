# ADR-0048 · Decoupled workflow runner, `run_workflow`, and plugin governance

Accepted 2026-12-26. Extends [ADR-0016](0016-agent-collaboration.md), [ADR-0037](0037-plugin-contributions.md), [ADR-0041](0041-orchestration-strategies.md), and [ADR-0046](0046-workflow-reports-retention-and-export.md).

## Context

Three structural tensions accumulated across Nuo's orchestration and plugin layers:

1. **Workflows were coupled exclusively to `[[schedules]]`.** Deterministic workflow packages (WASM guests and native `pipeline`/`parallel` strategies) were executed only inside `src/schedules/app.rs`. An interactive agent could not invoke an owner-approved workflow (such as `Review` or a custom `pipeline`) on demand inside a normal conversation without authoring a persistent background schedule.
2. **Duplicate orchestration in ACP.** `src/coordination.rs` (`coordinate_peers` with `pipeline` and `contract_net`) duplicated multi-step orchestration directly on top of ACP peer consultations, creating two competing ways to express deterministic multi-step execution.
3. **Silent breaking upgrades and missing graph diagnostics in `nuo-plugin-host`.** Replacing a shared `Tool` package with `plugin install DIR --force` checked only local package validity and did not verify whether existing installed `Agent` packages' `[bindings.tools]` SemVer constraints or required tool exports remained satisfied. Operators also lacked a single offline audit command for dependency, binding, collision, and orphan member health.

## Decision

### 1. Decouple deterministic workflow execution into `src/workflows/`

Promote workflow execution, action validation, and `StructuredReport` anti-forgery attestation out of `src/schedules/app.rs` into a top-level capability module `src/workflows/` (enforced by `scripts/check_architecture.py` to remain strictly independent of `hosting`, `composition`, `daemon`, `transport`, and `handlers`):

- `src/workflows/attestation.rs`: Single source of truth for `verify_structured_report` and `missing_historical_cycles`, decoupled from schedule ledger types.
- `src/workflows/runner.rs`: Schedule-independent `WorkflowRunner` executing any ABI 1/2 workflow package (WASM, `pipeline`, `parallel`) over an injected `WorkflowExecutor` trait, sharing `validate_action` and `map_read_status` with durable schedules in `src/schedules/app.rs`.
- `src/workflows/tool.rs`: Interactive `RunWorkflowTool` (`run_workflow`).

### 2. Expose Workflow-as-a-Tool (`run_workflow`) over `SpawnRuntime`

Keep `SpawnRuntime` (`nuo-agent`) as the single secure child execution primitive underneath both `spawn_agent` and `run_workflow`:

- **Do not route `spawn_agent` through `workflows`.** Atomic single-task delegation stays a direct primitive; deterministic multi-step orchestration layers cleanly on top of `SpawnRuntime` without indirection or recursion.
- **Explicit owner grant (`[collaboration].workflows`).** Add `workflows: Vec<String>` to `CollaborationConfig` in `server.toml`. It defaults to empty (tool unmounted). Grants accept either an exact 64-character lowercase SHA-256 revision digest or a logical workflow ID; logical IDs matching multiple installed revisions fail closed and require digest pinning.
- **Live synchronization without restart.** Both `daemon/schedules.rs` (watching `server.toml`) and `ThreadRegistry::install_config` hot-sync `[collaboration].workflows` onto hosted root sessions via `agent.replace_host_tools("workflows", ...)`.
- **Structural non-recursion and admission invariants.**
  - Subagents inherit only the static `ToolSet` and never receive `Origin::Host` dynamic tools, making recursive `run_workflow` calls structurally impossible.
  - `RunWorkflowTool` reserves `"run_workflow"` against plugin shadowing, declares `spawns_subagent() = true` and `uses_child_admission() = true` (preventing parent admission starvation), re-opens the pinned digest from disk on every invocation, revalidates every declared role through `SessionSpawn::revalidate` before execution and again after child-slot admission, and propagates parent turn and session cancellation.
  - Model arguments are bounded (`workflow`, `objective`, optional `settings` object merged over preset defaults, `max_tasks` in `1..=16`, `timeout_secs` in `10..=600`). `pages` is never model-writable; only validated preset defaults are passed to direct reads.
- **Native dual output.** `run_workflow` returns `ToolOutput::View { text, view, failed }` containing both a concise model-facing summary and a bounded declarative `UiView` (`WorkflowReport::to_ui_view` for attested structured reports, or a structured fallback view), rendered natively by CLI and Desktop.

### 3. Break Clean retirement of `src/coordination.rs` (`coordinate_peers`)

Remove `src/coordination.rs` and the `coordinate_peers` tool completely:

- Static multi-step orchestration (`pipeline`, `parallel`, WASM state machines) lives exclusively in `workflows`.
- ACP (`src/acp/`) remains purely focused on long-lived session consultation (`list_peers`, `delegate_to_peer`) and volatile group boards (`list_channels`, `open_channel`, `subscribe_to_channel`, `publish_to_channel`, `read_channel`, `update_channel_task`).

### 4. Harden plugin upgrade governance and add `plugin doctor`

- **Incompatible tool upgrade preflight (`nuo-plugin-host`).** Before `plugin install DIR --force` replaces an installed `Tool` package, inspect every installed `Agent` package in `roles/`: reject the upgrade if the new `Tool` package violates any `[bindings.tools]` SemVer constraint or drops a tool export used by a dependent `Agent`. Compatible upgrades (e.g., patch/minor upgrades within SemVer bounds preserving exports) proceed normally.
- **Offline dependency graph audit (`nuo-server plugin doctor [--json]`).** Read-only diagnostic command requiring no running daemon. Reports:
  - Corrupt or invalid installed packages (`tools/`, `roles/`, `providers/`);
  - Missing `[dependencies].tools` and broken/missing `[bindings.tools]` SemVer or exported tool names;
  - Duplicate tool name exports across installed `Tool` packages and unbound `Agent`s that would fail closed on ambiguity;
  - Missing `Agent` dependencies declared by installed workflow revisions (`apps/`);
  - Orphaned activated extension members (`nx-*`) whose source extension revision is no longer staged and that are unreferenced by any installed agent or workflow.
  Exits `0` when error-free (`ok: true`) and non-zero when errors exist.

## Boundaries and Deferred Scope

- Persistent multi-agent Group Chat (`Room` — durable multi-speaker thread transcripts, floor control, and CLI/Desktop group UI) and Workflow ABI 3 (`Action::Tool`, `Action::AwaitHuman`) are intentionally deferred to separate milestones to keep each boundary minimal and verifiable.
- Durable recurring workflows, spend ledgers, change triggers, and archive retention remain owned by `src/schedules/` ([ADR-0017](0017-durable-schedules.md), [ADR-0046](0046-workflow-reports-retention-and-export.md)).

## Verification

- `python3 scripts/check_architecture.py` enforces `workflows` capability isolation.
- Unit tests in `src/workflows/tests.rs`, `crates/nuo-persistence/src/config/tests.rs`, and `crates/nuo-plugin-host/src/lifecycle/doctor.rs` cover native `pipeline`/`parallel` execution, WASM attestation forgery rejection, cancellation, ambiguous workflow ID fail-closed resolution, role revalidation, `UiView` output, SemVer/export upgrade rejection, and `plugin doctor` graph diagnostics.
- Real-binary E2E tests in `tests/e2e/headless_roundtrip.rs` and `tests/e2e/plugin.rs` verify interactive `run_workflow` (including non-recursion and real `Review` v0.3.0 guest execution), `nuo-server plugin doctor --json`, and live breaking `Tool` upgrade refusal.
