# ADR-0049 · Workflow ABI 3: deterministic tool steps and live human gates

Accepted 2026-12-26. Extends [ADR-0041](0041-orchestration-strategies.md) and [ADR-0048](0048-decoupled-workflow-runner-and-plugin-governance.md).

[ADR-0051](0051-durable-workflow-questions.md) adds an explicit per-plan
option for durable owner questions. The unattended behavior below remains
the default.

## Context

Workflow ABI 2 restricted guests to four actions: `Run` (single child LLM turn), `Batch` (parallel child LLM turns), `Read` (host-side URL digest fetch), and `Commit` (settlement). Two real-world gaps remained:

1. **Deterministic checks paid unnecessary LLM overhead.** Inspecting repository files, running read-only code searches, or probing admitted read-only tool plugins required spawning a full subagent LLM round even when the workflow knew the exact tool call to issue.
2. **No interactive human decision gate.** Workflows running inside a live user session via `run_workflow` had no way to pause at a high-risk decision point and ask the live operator to choose an explicit option before proceeding or aborting.

## Decision

Introduce **Workflow ABI 3** (`nuo_app_sdk::ABI_V3 = 3`, opt-in via `orchestration.abi = 3` and `export_app_v3!`) while preserving 100% wire and runtime compatibility with ABI 1 and ABI 2 workflows:

### 1. `Action::Tool { role, tool, arguments }`

- Executes a single canonical, strictly read-only, non-effectful, non-interactive tool admitted to `role` via `SpawnRuntime::run_scheduled_tool` — **zero LLM tokens spent**.
- Enforces the exact same security boundaries as `Run` and `Read`:
  - `role` must be declared in the workflow manifest, granted in `[collaboration].spawn`, and pass live tamper/admission revalidation (`SessionSpawn::revalidate`);
  - Tool lookup matches canonical names only (no alias ambiguity); coordination/meta tools (`spawn_agent`, `ask_user`, `run_workflow`, ACP tools) and any mutating/effectful/interactive tool are unconditionally refused;
  - Executes inside a fresh read-only child `Agent` with `HumanChannelPosture::Autonomous`, enforcing workspace confinement (`[INV-SEC-28]`), deny rules, and plugin tool digest/admission checks;
  - Bounded to at most `32` deterministic tool calls per workflow cycle, with tool output UTF-8 truncated to `16 KiB` and returned in `Receipt { tool: Some(tool), ok: Some(ok), answer: Some(text), .. }`.

### 2. `Action::AwaitHuman { prompt, header, options }`

- Presents a bounded multiple-choice decision (`2..=4` distinct options) to the live interactive operator by reusing the session's existing `Agent::prompt_human_question` / `HumanRequestBroker` / `RoundEvent::UserQuestionRequest` pipeline — rendered natively by both CLI and Desktop without bespoke UI protocols.
- Bounded to at most `4` human prompts per workflow cycle. The workflow's execution deadline pauses during operator wait while still honoring immediate cancellation (`Interrupt` / session close).
- **Strict fail-closed unattended semantics:** in headless (`HumanChannelPosture::Autonomous`) sessions or background `[[schedules]]` runs, `Action::AwaitHuman` never blocks and never fabricates a human approval — it immediately returns `Receipt { role: "human", ok: Some(false), human_choice: None, .. }` so the workflow can branch safely (e.g., commit with `review_required = true`).

### 3. Strict ABI version isolation

- ABI 1 and ABI 2 guests cannot emit `Action::Tool` or `Action::AwaitHuman` (`Wasm::decide` rejects them) and never observe ABI 3 receipt fields (`tool`, `ok`, `human_choice`).
- Native host strategies (`pipeline`, `parallel`) remain ABI 2.

## Verification

- `nuo-app-sdk` unit tests verify ABI 3 action/receipt serialization and byte-for-byte ABI 2 receipt compatibility.
- `nuo-server` unit tests in `src/workflows/tests.rs` verify ABI 3 `Action::Tool` execution, tool budget enforcement, forbidden tool rejection, ABI 2 rejection of ABI 3 actions, `Action::AwaitHuman` interactive selection + fail-closed autonomous behavior, and real-binary E2E testing with an ABI 3 WASM extension.
