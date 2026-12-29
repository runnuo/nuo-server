# How-To Guides

Task-oriented guides for competent users. Each guide assumes you have completed [Getting Started](../tutorials/getting-started.md) — or installed the binary and run one turn via [Build and Run](build-and-run.md) — and know your way around the CLI.

---

## Guides

| Guide | Solves |
| :--- | :--- |
| [Build and Run](build-and-run.md) | Install the `nuo` binary, connect a provider on first run, and drive the terminal, headless, server, and thread surfaces. |
| [Connect a Model Provider](connect-a-provider.md) | Authenticate a model provider over the OAuth-subscription or API-key (BYOK) lane and verify it is usable. |
| [Manage Threads and Sessions](manage-threads.md) | List, resume, and terminate hosted threads; drive the server lifecycle. |
| [Session storage](session-storage.md) | Inspect journal sizes, compact a stopped instance and understand backup retention. |
| [Limit Concurrent Work](execution-limits.md) | Configure child agent and tool concurrency for each root session. |
| [Agent collaboration](agent-collaboration.md) | Grant creation, link hosted peers and coordinate board work. |
| [Run an application](apps.md) | Install an import-free WASM decision package and authorize a bounded schedule. |
| [Schedule scouts](scheduled-scouts.md) | Wake a saved thread and inspect local reports after restart. |
| [Trigger scouts and review changes](scout-events.md) | Connect local signals, track evidence and acknowledge alerts. |
| [Give a scout a bounded research goal](goal-scouts.md) | Let a scout choose follow-ups, request a review and stop within a shared budget. |
| [Run a scout team](scout-teams.md) | Survey several domains independently, review conflicting findings and produce one report. |
| [Run a recurring scout patrol](scout-patrols.md) | Schedule repeated team surveys, recheck older findings and track cumulative usage. |
| [Let a scout team plan its next cycle](scout-planning.md) | Adapt timing and research priorities and review proposed roster changes. |
| [Explore and share new findings](scout-exploration.md) | Use spare patrol attempts to investigate a new subject and share a verified clue with another patrol. |
| [Manage a patrol's research agenda](scout-agenda.md) | Review questions grounded in two survey findings and limit how long each may be investigated. |
| [Set a patrol's research strategy](scout-strategy.md) | Define milestones and share a lifetime investigation budget across questions. |
| [Revise a patrol's milestones](scout-evolution.md) | Review evidence for adding, splitting, merging or retiring research milestones. |
| [Evaluate a patrol's milestone changes](scout-evaluation.md) | Check which new milestones yielded lasting answers and how much investigation they took. |
| [Give a patrol feedback](scout-learning.md) | Prioritize useful findings, challenge a claim and inspect how past reviews influence research. |
| [Review a scout team's roster](scout-governance.md) | Approve, reject or undo a change and limit automatic additions. |
| [Check fixed pages before a patrol](scout-watch.md) | Defer unchanged waves within a bounded refresh interval. |
| [Check a scout patrol against public sources](scout-field-trial.md) | Compare citations, roster changes, false alerts and usage over two cycles. |
| [Inspect Token Usage](inspect-usage.md) | Read cross-session token consumption, context accounting, and provider allowances. |
| [Project Instructions](project-instructions.md) | Add repository-owned instructions under `.nuo/instructions/`, scoped to a role, provider, connection, or model. |
| [User Instructions](user-instructions.md) | Add cross-project instructions in `agent.toml` with the same selectors and ordering. |
| [Role Plugins](role-plugins.md) | Package declarative roles with identity, Tool Plugin dependencies, tool selections, and permission posture. |
| [Answer Language](answer-language.md) | Declare the language the agent answers in (`/language zh-CN`) so it does not drift into English as the session runs. |

For the server Quick Start, consult the [README Quick Start](../../README.md#quick-start). For CLI commands and terminal interaction, see [`runnuo/nuo-cli`](https://github.com/runnuo/nuo-cli).
