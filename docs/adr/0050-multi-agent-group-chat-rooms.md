# ADR-0050 · Multi-agent group chat (`Room`) over unified durable threads

Accepted 2026-12-26. Extends [ADR-0016](0016-agent-collaboration.md) and [ADR-0032](0032-agent-and-app-boundaries.md).

## Context

Nuo already supports single-agent threads, ephemeral subagent delegation (`spawn_agent`), deterministic multi-step workflows (`workflows` / `run_workflow`), and inter-session ACP consultation (`delegate_to_peer`). What remained missing was an **interactive, persistent multi-agent group chat** where an operator can gather multiple distinct agents (any built-in role or installed Agent plugin such as `developer`, `philosophist`, `operator`, or `auditor`) in one shared conversation, address them collectively or via `@mention`, and inspect a durable speaker-attributed transcript across CLI and Desktop.

Building a parallel `RoomSession` / `RoomDriver` / `RoomWire` stack would duplicate session persistence, context projection, workspace trust, permissions, tools, tabs, and client state machines.

## Decision

### 1. Model a `Room` as a durable thread with a persisted multi-agent roster

Keep a single unified thread lifecycle across persistence, server, Wire 50, CLI, and Desktop:

- **`nuo_protocol::room`**: Introduces `RoomMember { id, name }`, `FloorMode` (`MentionOrRoundRobin` | `MentionOnly`), and `RoomConfig { name, members (2..=8), mode, max_turns_per_round (1..=8) }`.
- **SQLite Migration 14 (`0014_thread_room_config.sql`)**: Adds a single nullable JSON-validated column `room_config_json` to `thread_policies` (`NULL` = standard single-agent thread; `NOT NULL` = group chat room).
- **Backward-compatible Wire 50 projection**:
  - `Message` gains optional `speaker_id: Option<String>` and `speaker_name: Option<String>` (`#[serde(default, skip_serializing_if = "Option::is_none")]`, stripped by `Message::to_wire`).
  - `HarnessSnapshot` gains optional `room: Option<RoomConfig>`.
  - `RoundEvent::SpeakerStarted { agent_id, agent_name }` announces each speaker boundary in live streams before its first token arrives.

### 2. Deterministic Floor Control and cross-speaker attribution

When a user prompt arrives on a thread with an active `RoomConfig`:

1. `RoomConfig::select_speakers(prompt)` deterministically resolves `@id`, `@name`, `@all`/`@everyone` (ignoring email addresses), or falls back to roster order (`MentionOrRoundRobin`) / lead member (`MentionOnly`), always bounded by `max_turns_per_round` (hard ceiling `8`) so agents can never trigger infinite reply loops.
2. The server runs the selected speakers sequentially inside a single `RoundLifecycle` cancellation scope (one `Interrupt` / `Esc` halts the entire group round immediately):
   - Activates each speaker's `AgentDefinition` (instructions, capabilities, permission scope, confinement);
   - Emits `RoundEvent::HarnessState` (with active speaker + `room`) and `RoundEvent::SpeakerStarted`;
   - Supplies a concise group-chat framing note so each agent sees prior speakers' attributed responses (`[SpeakerName]: ...`) without confusing another agent's voice for its own;
   - Stamps `speaker_id` and `speaker_name` durably on every `Role::Assistant` message produced during that speaker's turn.
3. Operators manage rooms uniformly across CLI, Desktop, and Headless via `/room` slash commands (`status`, `create`, `add`, `remove`, `mode`, `name`, `close`), registered in `CommandCatalog` for tab completion.

### 3. Native CLI and Desktop UX

- **CLI (`nuo-cli` / `nuo-view`)**: Thread header renders the room label (`Room · Developer, Philosophist` or `<name> (N)`) alongside posture tokens; conversation timeline renders distinct speaker labels both during live streaming and on persisted thread resume.
- **Desktop (`nuo-desktop`)**: Header rail displays the room title/member count and highlights the active speaker while streaming; timeline renders speaker pills above each attributed assistant turn.

## Boundaries

- Group chat is a **host-native thread capability**, not a plugin kind: every installed Agent package participates automatically without bespoke group-chat code.
- Concurrent simultaneous talking (parallel unsolicited replies) is deliberately excluded; deterministic turn ordering keeps transcripts coherent, budgets bounded, and `Interrupt` instantaneous.

## Verification

- `nuo-protocol` unit tests validate `RoomConfig` invariants and deterministic `@mention` / `@all` / email-exclusion / mode / turn-cap floor control.
- `nuo-persistence` migration and session round-trip tests verify Migration 14 upgrade from v13 and durable `room_config_json` + speaker-attributed `Message` persistence.
- `nuo-server` unit & real-binary E2E tests verify `/room create`, multi-speaker sequential execution, `@mention` routing, cross-speaker transcript visibility, durable reload, and `/room close`.
- `nuo-cli` and `nuo-desktop` unit/render tests verify room header display and live + restored speaker attribution.
