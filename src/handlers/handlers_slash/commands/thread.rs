//! Session, thread, and role commands.

use super::super::record::{
    record_ack, record_command, record_command_with_duration, record_error,
};
use super::super::session_ops::{
    fork_current_session, restore_session_runtime, start_fresh_session_with_role,
    supersede_for_session_switch, switch_role_in_place,
};
use crate::handlers::handlers_slash::SlashEnv;
use crate::hosting::thread_driver::send_harness_state_for_session;
use crate::hosting::thread_view::{build_sessions_overview, short_session_id};
use nuo_agent::Agent;
use nuo_persistence::thread::ThreadSession;
use nuo_plugin_host::roles::{ROLE_PLUGIN_TRUST_SCOPE, evaluate_role_plugin_admission};
use nuo_protocol::{AgentResponse, CommandResult, LoopStatus};
use nuo_trust::Admission;
use std::sync::Arc;
use tokio::sync::mpsc;

/// `/title [text]` — name this thread.
///
/// - `/title <text>` sets the title to `text` on one line. It is the only composer spelling
///   for the wire's `AgentRequest::RenameThread`, so renaming a thread has one
///   implementation and is reachable without a client-specific surface.
/// - `/title` distills a fresh title from the **conversation itself**
///   ([`nuo_protocol::transcript_excerpt`]: the opening turn plus the newest
///   ones), which is what "update the title" means. The automatic titler never
///   revisits a stored title ( `[INV-TITLE-01]`), so without this the
///   first prompt would name the thread forever.
///
/// An in-flight background distillation is not aborted here: it re-reads the
/// title after its provider call and bails when one exists, so the two writers
/// cannot both win and the worst case is one wasted request. Threading the
/// driver's titler handle through `SlashEnv` to save that request would cost
/// every slash handler a parameter for a race that is already safe.
///
/// The one model call is awaited inline, like `/compact`'s compaction. That is
/// not a shortcut: the dispatcher brackets every act with a ledger observation
/// ( `[INV-CMD-07]`), so an act that finished in a detached task would
/// be recorded *after* the bracket had already concluded that nothing was
/// written. Streaming rounds are unaffected either way — they run in their own
/// tasks and write to the client directly.
pub(crate) async fn title(env: SlashEnv<'_>, name: &str, args: &str, _parts: &[&str]) {
    let SlashEnv {
        agent,
        resp_tx,
        session,
        ..
    } = env;
    match apply_title(agent, session, resp_tx, Some(args)).await {
        Ok(title) => {
            record_ack(
                session,
                resp_tx,
                name,
                args,
                format!("Thread title: {title}"),
            )
            .await
        }
        Err(error) => record_error(session, resp_tx, name, args, error).await,
    }
}

/// The title policy, independent of the slash environment it was invoked from:
/// resolve the new name, write it through the one rename path, and report the
/// outcome. The handler above only turns `Ok`/`Err` into a ledger reply.
///
/// `explicit` is the raw argument text; blank (or whitespace-only) means
/// "distill it from the conversation", which is why the trimming lives here and
/// not at the call site — a policy that depends on every caller remembering to
/// trim is not a policy. An explicit title is normalized to single spaces for
/// the same reason [`nuo_protocol::clean_title`] keeps only the first line: a
/// title occupies one row of chrome.
pub(crate) async fn apply_title(
    agent: &Agent,
    session: &Arc<ThreadSession>,
    resp_tx: &mpsc::UnboundedSender<AgentResponse>,
    explicit: Option<&str>,
) -> Result<String, String> {
    let explicit = explicit
        .map(|text| text.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|text| !text.is_empty());
    let title = match explicit {
        Some(text) => text,
        None => {
            let transcript = session.full_transcript().await;
            let Some(excerpt) = nuo_protocol::transcript_excerpt(&transcript) else {
                return Err(
                    "This thread has no conversation to title yet. Send a message, or name it \
                     yourself with `/title <text>`."
                        .to_string(),
                );
            };
            agent
                .generate_session_title(&excerpt)
                .await
                .map_err(|error| format!("Could not generate a title: {error}"))?
        }
    };
    crate::handlers::handlers_thread::apply_rename(
        session,
        resp_tx,
        session.id().await,
        Some(title.clone()),
    )
    .await?;
    Ok(title)
}

pub(crate) async fn agent(mut env: SlashEnv<'_>, name: &str, args: &str, parts: &[&str]) {
    let SlashEnv {
        resp_tx, session, ..
    } = env;
    // `/agent [id] [--new]`:
    // With no argument, list available built-in and global custom roles.
    // With an id, hot-swap the active role profile on the current thread in
    // place; pass `--new` / `-n` to start a fresh thread with that role.
    let target = parts.get(1).map(|s| s.trim()).filter(|s| !s.is_empty());
    match target {
        None => {
            let registry = nuo_plugin_host::roles::AgentDefinitionRegistry::load();
            let mut lines = Vec::new();

            let current = session
                .active_role()
                .await
                .or_else(|| session.role())
                .unwrap_or_else(|| "developer".to_string());
            let ws_str = session
                .workspace_root()
                .map(|r| format!(" ({})", r.display()))
                .unwrap_or_default();
            lines.push(format!("Active agent: `{current}`{ws_str}\n"));

            lines.push("Available agents:".to_string());
            lines.push("  Built-in agents:".to_string());
            for preset in nuo_protocol::AgentSelection::ALL {
                lines.push(format!(
                    "    • `{}` — {}",
                    preset.as_str(),
                    preset.description()
                ));
            }

            if !registry.is_empty() {
                lines.push(String::new());
                lines.push("  Installed agents:".to_string());
                let now_s = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                let grants = session
                    .persistence()
                    .load_workspace_trust_grants_blocking(ROLE_PLUGIN_TRUST_SCOPE);
                for (id, plugin) in &registry.plugins {
                    let m = &plugin.manifest;
                    let desc = m.description.as_deref().unwrap_or(m.name.as_str());
                    let admission = grants.as_ref().map_or(Admission::Pending, |grants| {
                        evaluate_role_plugin_admission(plugin, grants, now_s)
                    });
                    let admission_info = match admission {
                        Admission::NotRequired => String::new(),
                        _ => format!(" [admission: {}]", admission.as_str()),
                    };
                    let unbound_info = if !m.workspace_bound() {
                        " [unbound]"
                    } else {
                        ""
                    };
                    let tools_info = if !m.capabilities.tools.is_empty()
                        && m.capabilities.tools != vec!["*".to_string()]
                    {
                        format!(" [tools: {}]", m.capabilities.tools.join(", "))
                    } else {
                        String::new()
                    };
                    lines.push(format!(
                        "    • `{id}`{unbound_info}{tools_info}{admission_info} — {desc}"
                    ));
                }
            }

            lines.push(String::new());
            lines.push(
                "Usage: `/agent <id>` to switch agents in place, `/agent <id> --new` for a fresh thread, or `/agent approve|revoke <id>` for plugin admission."
                    .to_string(),
            );

            record_command(
                session,
                resp_tx,
                name,
                args,
                CommandResult::Text(lines.join("\n")),
            )
            .await;
        }
        Some("approve") | Some("revoke") => {
            let verb = target.unwrap_or("approve");
            let Some(plugin_id) = parts.get(2).map(|s| s.trim()).filter(|s| !s.is_empty()) else {
                record_error(
                    session,
                    resp_tx,
                    name,
                    args,
                    format!("Usage: `/agent {verb} <plugin-id>`"),
                )
                .await;
                return;
            };
            let Some(plugin) = nuo_plugin_host::roles::AgentDefinitionRegistry::load_one(plugin_id)
            else {
                record_error(
                    session,
                    resp_tx,
                    name,
                    args,
                    format!("No installed agent named `{plugin_id}`."),
                )
                .await;
                return;
            };
            let now_s = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let res = if verb == "approve" {
                nuo_plugin_host::roles::approve_role_plugin(session.persistence(), &plugin, now_s)
            } else {
                nuo_plugin_host::roles::deny_role_plugin(session.persistence(), &plugin)
            };
            if let Err(error) = res {
                record_error(session, resp_tx, name, args, error).await;
                return;
            }
            // If this plugin is currently active on the session, apply its
            // effective confinement posture immediately.
            if env.agent.active_role().as_deref() == Some(plugin_id)
                && let Some(activation) = crate::composition::role_plugins::activate_role(
                    env.agent,
                    plugin_id,
                    session.persistence(),
                    session.workspace_root(),
                )
                && env.shared_confinement.is_confined() != activation.default_confined
            {
                env.shared_confinement
                    .set_confined(activation.default_confined);
                let thread_id = session.id().await;
                let _ = resp_tx.send(nuo_agent::orchestration::round_response(
                    &thread_id,
                    nuo_protocol::RoundEvent::ConfinementChanged(activation.default_confined),
                ));
                let _ = resp_tx.send(nuo_agent::orchestration::round_response(
                    &thread_id,
                    nuo_protocol::RoundEvent::HarnessState(nuo_protocol::HarnessSnapshot {
                        loop_status: nuo_protocol::LoopStatus::Idle,
                        round_counter: session.round_counter().await,
                        unattended: session.unattended().await,
                        confined: env.shared_confinement.is_confined(),
                        workspace_security: env.agent.workspace_security(),
                        retry_pending: false,
                        role: Some(plugin_id.to_string()),
                        agent_name: Some(activation.switched.name.clone()),
                        room: session.room_config(),
                        workspace: session
                            .workspace_root()
                            .map(|w| w.to_string_lossy().to_string()),
                    }),
                ));
            }
            let verb_past = if verb == "approve" {
                "Approved"
            } else {
                "Revoked"
            };
            record_command(
                session,
                resp_tx,
                name,
                args,
                CommandResult::Text(format!(
                    "{verb_past} role plugin `{plugin_id}` (digest `{}`).",
                    &plugin.content_digest[..plugin.content_digest.len().min(12)]
                )),
            )
            .await;
        }
        Some(role_id) => {
            let role_id_owned = match nuo_plugin_host::roles::canonical_role_id(role_id) {
                Ok(role) => role,
                Err(error) => {
                    record_error(session, resp_tx, name, args, error).await;
                    return;
                }
            };
            let role_id = role_id_owned.as_str();
            let force_new = parts.iter().any(|&p| p == "--new" || p == "-n");
            if force_new {
                let current_workspace = session.workspace();
                start_fresh_session_with_role(&mut env, role_id, current_workspace, name, args)
                    .await;
            } else {
                switch_role_in_place(&mut env, role_id, name, args).await;
            }
        }
    }
}

pub(crate) async fn search(
    env: SlashEnv<'_>,
    cmd: &str,
    name: &str,
    args: &str,
    _parts: &[&str],
    start_instant: std::time::Instant,
) {
    let SlashEnv {
        resp_tx, session, ..
    } = env;
    let query = cmd.strip_prefix("/search").unwrap_or("").trim();
    if query.is_empty() {
        record_command(
            session,
            resp_tx,
            name,
            args,
            CommandResult::Text("Usage: /search <query>".to_string()),
        )
        .await;
    } else {
        // Lexical ranking over the live transcript + command ledger.
        // The embedding-index machinery (persisted vectors from a
        // hash-based mock provider) was real cost with no semantics;
        // until a real embedding provider exists, `/search` is
        // deterministic lexical scoring over the in-memory transcript
        // — no index file, no rewrite per search.
        let messages = session.full_transcript().await;
        let commands = session.commands().await;
        let hits = crate::hosting::search_lexical::search(query, &messages, &commands, 5);
        let hits = hits
            .into_iter()
            .map(|hit| nuo_protocol::SearchHit {
                text: hit.text,
                score: hit.score,
            })
            .collect::<Vec<_>>();
        if hits.is_empty() {
            record_command(
                session,
                resp_tx,
                name,
                args,
                CommandResult::Text("No matching messages in this session.".to_string()),
            )
            .await;
        } else {
            record_command_with_duration(
                session,
                resp_tx,
                name,
                args,
                CommandResult::Search {
                    query: query.to_string(),
                    hits,
                },
                Some(start_instant.elapsed().as_millis() as u64),
            )
            .await;
        }
    }
}

/// `/threads` — list, or resume the thread whose id prefix matches.
///
/// `[INV-CMD-14]`: this is the **only** threads spelling the
/// dispatcher admits. `/sessions`, `/session` and `/resume` were aliases of this
/// command, and the client routed `/sessions` locally while the other two came
/// over the wire — one action with two mechanisms, decided by which layer saw
/// the draft first. The alias family is gone; the argument slot is this
/// command's own.
pub(crate) async fn threads(env: SlashEnv<'_>, name: &str, args: &str, parts: &[&str]) {
    match parts.get(1).copied() {
        // `/threads <id>` — the same flow the picker's Enter key drives. The
        // retired "resume the most recent thread" guess is gone: without an id
        // this is a listing, never a switch.
        Some(id) => open_thread(env, name, args, id).await,
        // Bare `/threads`: open the picker.
        None => {
            let overview_fut = build_sessions_overview(env.session);
            let record_fut = record_command(
                env.session,
                env.resp_tx,
                name,
                args,
                CommandResult::Text(String::new()),
            );
            let (overview, ()) = tokio::join!(overview_fut, record_fut);
            let _ = env.resp_tx.send(AgentResponse::ThreadsOverview(overview));
            let _ = env.resp_tx.send(AgentResponse::OpenThreadsPanel);
        }
    }
}

/// Switch the hosted session to the thread `target` names (an id or an id
/// prefix), publishing the whole replaced document so a resume looks like a
/// resume in every client.
async fn open_thread(mut env: SlashEnv<'_>, name: &str, args: &str, target: &str) {
    let SlashEnv {
        agent,
        resp_tx,
        session,
        lifecycle,
        provider_for_task,
        ref mut provider_usage,
        ..
    } = env;
    let Some(id) = resolve_thread_target(session, target).await else {
        record_error(
            session,
            resp_tx,
            name,
            args,
            format!("No thread matches `{target}`."),
        )
        .await;
        return;
    };
    let current_id = session.id().await;
    if current_id == id {
        let status = if lifecycle.is_running().await {
            LoopStatus::Running
        } else {
            LoopStatus::Idle
        };
        send_harness_state_for_session(resp_tx, &current_id, agent, session, status).await;
        return;
    }
    supersede_for_session_switch(lifecycle, agent, resp_tx).await;
    match session.open(&id).await {
        Ok(()) => {
            // Full restore of the session-scoped runtime the bootstrap skipped
            // in Picker mode: todos, disabled tools, round counter, and
            // ThreadStart hooks. Opening a prior session is a resume.
            restore_session_runtime(
                session,
                agent,
                resp_tx,
                nuo_protocol::HookStartSource::Resume,
            )
            .await;
            let transcript =
                nuo_sessions::project_transcript_for_wire(session.full_transcript().await);
            let _ = resp_tx.send(AgentResponse::ConversationReplaced {
                // `[INV-TAB-13]`: the id being left addresses the tab.
                previous_id: current_id.clone(),
                thread_id: session.id().await,
                messages: transcript,
                commands: session.commands().await,
                round_interrupts: session.round_interrupts().await,
            });
            // The live provider tracks the opened session's own provider pin
            // (or the global default).
            crate::handlers::handlers_provider::reapply_session_selection(
                env.config,
                agent,
                provider_for_task,
                session,
                resp_tx,
                provider_usage,
            )
            .await;
            record_command(
                session,
                resp_tx,
                name,
                args,
                CommandResult::Text(format!(
                    "Opened thread {}.",
                    short_session_id(&session.id().await)
                )),
            )
            .await;
            send_harness_state_for_session(
                resp_tx,
                &session.id().await,
                agent,
                session,
                LoopStatus::Idle,
            )
            .await;
        }
        Err(error) => {
            record_error(session, resp_tx, name, args, error).await;
        }
    }
}

/// Resolve a thread id or unambiguous id prefix to a stored thread id.
///
/// An exact id always wins. A prefix that matches more than one thread is
/// ambiguous and resolves to nothing: silently picking the first match would
/// resume a thread the operator cannot see, which is the same class of defect as
/// dropping the argument entirely.
pub(crate) async fn resolve_thread_target(session: &ThreadSession, target: &str) -> Option<String> {
    let ids = build_sessions_overview(session)
        .await
        .into_iter()
        .map(|row| row.id);
    resolve_target_from_ids(ids, target)
}

/// Match `target` against a set of thread ids: exact first, then an unambiguous prefix.
///
/// An exact id wins outright — it is the only reading that cannot be a coincidence, even when
/// it happens to be a prefix of a *different* thread's id. A prefix matching more than one
/// thread resolves to nothing: silently picking the first would resume a thread the operator
/// cannot see, which is the same class of defect as dropping the argument.
pub(crate) fn resolve_target_from_ids(
    ids: impl Iterator<Item = String>,
    target: &str,
) -> Option<String> {
    let ids: Vec<String> = ids.collect();
    if let Some(exact) = ids.iter().find(|id| id.as_str() == target) {
        return Some(exact.clone());
    }
    let mut prefixes = ids.into_iter().filter(|id| id.starts_with(target));
    let first = prefixes.next()?;
    if prefixes.next().is_some() {
        return None;
    }
    Some(first)
}

pub(crate) async fn fork(env: SlashEnv<'_>, name: &str, args: &str, _parts: &[&str]) {
    let SlashEnv {
        resp_tx, session, ..
    } = env;
    fork_current_session(session, resp_tx, name, args).await;
}

pub(crate) async fn tree(env: SlashEnv<'_>, name: &str, args: &str, _parts: &[&str]) {
    let SlashEnv {
        resp_tx, session, ..
    } = env;
    let tree = session.tree().await;
    let _ = resp_tx.send(AgentResponse::ThreadTreeSnapshot {
        thread_id: session.id().await,
        tree: tree.clone(),
    });
    let _ = resp_tx.send(AgentResponse::OpenTreePanel);
    record_ack(
        session,
        resp_tx,
        name,
        args,
        format!(
            "Session DAG Tree has {} nodes and {} branch leaves.",
            tree.entries.len(),
            tree.leaves().len()
        ),
    )
    .await;
}
