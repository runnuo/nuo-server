# Architecture Decision Records (`nuo-server`)

See [ADR-0013](0013-daemon-composition.md) for daemon composition and [ADR-0014](0014-round-retrieval.md) for retrieval.

| ID | Title | Status | Date |
| :--- | :--- | :--- | :--- |
| [ADR-0012](0012-nuo-server-is-a-thin-daemon-host-over-nuo-lib.md) | `nuo-server` is a thin daemon host over `nuo-lib` | Superseded by ADR-0013 | 2026-12-08 |
| [ADR-0013](0013-daemon-composition.md) | Daemon composition and integration tests | Accepted | 2026-12-20 |
| [ADR-0014](0014-round-retrieval.md) | Thread-scoped retrieval and ephemeral evidence | Accepted | 2026-12-24 |
| [ADR-0015](0015-personal-memory.md) | Personal memory and role storage | Accepted | 2026-12-24 |
| [ADR-0016](0016-agent-collaboration.md) | Creation grants, live links and cooperative work | Accepted | 2026-12-24 |
| [ADR-0017](0017-durable-schedules.md) | Durable scheduling for supervised agents | Accepted | 2026-12-24 |
| [ADR-0018](0018-scout-events-and-findings.md) | Event triggers, scoped findings and review alerts | Accepted | 2026-12-24 |
| [ADR-0019](0019-goal-driven-scouts.md) | Goal-driven scouts under host supervision | Accepted | 2026-12-24 |
| [ADR-0020](0020-scout-teams.md) | Multi-domain scout teams with one attempt budget | Accepted | 2026-12-24 |
| [ADR-0021](0021-scout-patrols.md) | Recurring scout teams and evidence rechecks | Accepted | 2026-12-24 |
| [ADR-0022](0022-scout-planning.md) | Evidence-based planning within a patrol | Accepted | 2026-12-24 |
| [ADR-0023](0023-scout-governance.md) | Owner control of scout roster changes | Accepted | 2026-12-24 |
| [ADR-0024](0024-scout-citations.md) | Stable citations and survey evidence | Accepted | 2026-12-25 |
| [ADR-0025](0025-scout-exploration.md) | Bounded exploration and sharing between patrols | Accepted | 2026-12-25 |
| [ADR-0026](0026-scout-learning.md) | Learning from patrol reviews and owner feedback | Accepted | 2026-12-25 |
| [ADR-0027](0027-scout-agenda.md) | Owner-authorized research questions across patrol cycles | Accepted | 2026-12-25 |
| [ADR-0028](0028-scout-strategy.md) | Milestones and shared research budgets | Accepted | 2026-12-25 |
| [ADR-0029](0029-scout-evolution.md) | Owner-approved changes to scout milestones | Accepted | 2026-12-25 |
| [ADR-0030](0030-scout-evaluation.md) | Evaluating changes to scout milestones | Accepted | 2026-12-25 |
| [ADR-0031](0031-scout-source-watch.md) | Deferring fixed-source patrols | Proposed | 2026-12-25 |
| [ADR-0032](0032-agent-and-app-boundaries.md) | Agent identity, portable messages and application decisions | Proposed | 2026-12-25 |
| [ADR-0033](0033-source-nominations.md) | Source nominations and publisher identity | Proposed | 2026-12-25 |
| [ADR-0034](0034-app-batches-and-publication.md) | Application batches, tracking and owner decisions | Proposed | 2026-12-25 |
| [ADR-0035](0035-app-change-triggers-and-migration.md) | Change inputs and reversible schedule migration | Proposed | 2026-12-25 |
| [ADR-0036](0036-app-accounting-and-proposals.md) | Application accounting and owner-approved edits | Proposed | 2026-12-25 |
| [ADR-0037](0037-plugin-contributions.md) | Plugin packages and contributions | Proposed | 2026-12-25 |
| [ADR-0038](0038-revision-activation.md) | Immutable revisions and explicit activation | Proposed | 2026-12-25 |
| [ADR-0039](0039-extension-actions.md) | Server actions across CLI and Desktop | Proposed | 2026-12-25 |
| [ADR-0040](0040-hosted-orchestration.md) | Hosted decisions and schedule ownership | Proposed | 2026-12-25 |
| [ADR-0041](0041-orchestration-strategies.md) | Hosted orchestration strategies | Accepted | 2026-12-25 |
| [ADR-0042](0042-workflow-deadlines-and-recovery.md) | Workflow deadlines and recovery | Accepted | 2026-12-25 |
| [ADR-0043](0043-workflow-revision-switches.md) | Checked workflow revision switches | Accepted | 2026-12-25 |
| [ADR-0044](0044-workflow-setup.md) | Owner-reviewed workflow inputs | Accepted | 2026-12-25 |
| [ADR-0045](0045-workflow-lifecycle.md) | Online workflow lifecycle and retained history | Accepted | 2026-12-25 |
| [ADR-0046](0046-workflow-reports-retention-and-export.md) | Structured workflow reports, hot/cold history retention, and filtered export | Accepted | 2026-12-25 |
| [ADR-0047](0047-proactive-discovery-and-online-review.md) | Proactive discovery, bounded search-then-read receipts, and online nomination review | Accepted | 2026-12-25 |
| [ADR-0048](0048-decoupled-workflow-runner-and-plugin-governance.md) | Decoupled workflow runner, `run_workflow`, and plugin governance | Accepted | 2026-12-26 |
| [ADR-0049](0049-workflow-abi-v3-tool-and-human-gates.md) | Workflow ABI 3: deterministic tool steps and live human gates | Accepted | 2026-12-26 |
| [ADR-0050](0050-multi-agent-group-chat-rooms.md) | Multi-agent group chat (`Room`) over unified durable threads | Accepted | 2026-12-26 |
| [ADR-0051](0051-durable-workflow-questions.md) | Durable owner questions in scheduled workflows | Accepted | 2026-12-26 |
| [ADR-0052](0052-incremental-attempt-accounting.md) | Incremental persistence of request attempts | Proposed | 2026-12-29 |
| [ADR-0053](0053-session-journal-checkpoints.md) | Recoverable checkpoints for all session journal records | Proposed | 2026-12-29 |
| [ADR-0054](0054-journal-backup-generations.md) | Independent rolling journal backups with verified file reuse | Proposed | 2026-12-29 |
| [ADR-0055](0055-live-thread-capabilities.md) | Live thread skills and MCP controls | Proposed | 2026-12-29 |
| [ADR-0056](0056-portable-skill-installation.md) | Portable skill installation and bundle receipts | Proposed | 2026-12-29 |
