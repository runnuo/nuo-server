//! Provider- and model-facing commands.
//!
//! `/models` and `/connections` are client-owned surfaces answered in
//! [`super::super::dispatch`], so no server handler exists here for them. What
//! remains is server-side provider usage/quota reporting plus the
//! provider-bound `/compact` and `/retry` acts.

use super::super::record::{record_command, record_error, record_invocation};
use crate::composition::agent_setup::active_context_window;
use crate::handlers::handlers_chat::refuse_if_no_provider;
use crate::handlers::handlers_slash::SlashEnv;
use nuo_agent::orchestration::{
    RoundInput, compact_round_history, round_response, send_compaction,
};
use nuo_context::budget::ContextProjectionSettings;
use nuo_protocol::CommandResult;

/// The refusal a manual fold returns while a round is live, if one is live.
///
/// Split out of the handler so the decision and the exact words are pinned by a
/// test that does not need a whole dispatcher environment.
///
/// A fold needs a *settled* window. Mid-round, the live `round_history` and the
/// committed prefix are both moving: the handler would fold the prefix it can
/// see, commit it, and the running round would then re-send messages that were
/// just folded away — or append onto a parent the horizon had already moved
/// past.
///
/// `is_running` is the right predicate, and it is worth saying why rather than
/// leaving the next reader to wonder about the unwinding window: every stop path
/// for a round goes through [`RoundLifecycle::cancel_current`], which *takes* the
/// token out of its slot, so "a round is present but cancelled" is not a state the
/// lifecycle can hold. A second `is_settled` predicate would have been
/// `!is_running` under a different name. (The round that is *finishing its last
/// turn* still holds an uncancelled token and is correctly reported as running;
/// `/compact` is dispatched by the same driver that finishes it, so the two cannot
/// interleave.)
///
/// `/retry` refuses for the same reason. The round also folds itself the moment it
/// crosses the gate, so the honest answer is "nothing to do here yet", not a
/// queued intent that fires later at a moment the user cannot predict.
fn manual_fold_refusal(round_running: bool) -> Option<&'static str> {
    round_running.then_some(
        "Cannot compact while a round is running — the window is still being written to. \
         The round folds context itself when it crosses the gate; to fold now, stop it \
         with Esc Esc and run /compact again.",
    )
}

pub(crate) async fn compact(env: SlashEnv<'_>, name: &str, args: &str, _parts: &[&str]) {
    let SlashEnv {
        agent,
        resp_tx,
        session,
        lifecycle,
        ..
    } = env;
    if let Some(refusal) = manual_fold_refusal(lifecycle.is_running().await) {
        record_command(
            session,
            resp_tx,
            name,
            args,
            CommandResult::Text(refusal.to_string()),
        )
        .await;
        return;
    }
    let mut current = session.model_window().await;
    let settings = ContextProjectionSettings::for_window(active_context_window(agent))
        .for_request(agent.estimate_next_request_tokens(&current));

    let _ = resp_tx.send(round_response(
        &session.id().await,
        nuo_protocol::RoundEvent::Notice(
            nuo_protocol::AgentNotice::new(
                nuo_protocol::NoticeKind::CommandAck,
                nuo_protocol::NoticeSeverity::Info,
                "Compacting Context",
                nuo_protocol::NoticeSource::Harness,
            )
            .with_body("Synthesizing completed rounds into structured checkpoint..."),
        ),
    ));

    let mut extra = Vec::new();
    let trimmed = args.trim();
    if !trimmed.is_empty() {
        extra.push(format!(
            "User Focus / Instructions for Compaction: {}",
            trimmed
        ));
    }

    // Every message in the window the operator is looking at is committed, so
    // the whole list is the cursor. What survives the fold is the token budget's
    // choice, not a round count.
    let committed_len = current.len();
    let observers = agent.compaction_observers();
    let session_adapter = crate::hosting::agent_adapters::ThreadSessionAdapter::into_port(
        std::sync::Arc::clone(session),
    );
    match compact_round_history(
        &mut current,
        committed_len,
        &session_adapter,
        &settings,
        Some(agent.provider.clone()),
        Some(&observers),
        extra,
    )
    .await
    {
        Ok(Some(report)) => {
            record_invocation(session, name, args).await;
            let session_id = session.id().await;
            send_compaction(resp_tx, &session_id, &report.checkpoint);
            if !report.satisfied {
                let _ = resp_tx.send(round_response(
                    &session_id,
                    nuo_protocol::RoundEvent::Notice(
                        nuo_protocol::AgentNotice::new(
                            nuo_protocol::NoticeKind::ReviewAlert,
                            nuo_protocol::NoticeSeverity::Warning,
                            "Compaction could not bring the window under the limit",
                            nuo_protocol::NoticeSource::Harness,
                        )
                        .with_body(format!(
                            "The compacted window is {} tokens; this model's compaction gate is {}. \
                             Run /compact again or switch to a larger window.",
                            report.checkpoint.window_tokens_after,
                            settings.budget.compaction_threshold_tokens
                        )),
                    ),
                ));
            }
        }
        Ok(None) => {
            // `None` covers two honest outcomes, and neither is "no history":
            // the request window already fits the post-compaction target, or a
            // summary of the oldest rounds would not be smaller than the rounds
            // themselves (so nothing was committed). Naming the wrong one is how
            // a working `/compact` reads as broken.
            record_command(
                session,
                resp_tx,
                name,
                args,
                CommandResult::Text(format!(
                    "Nothing to fold — the request window already fits the post-compaction \
                     target of {} tokens, or a summary of the oldest rounds would not be \
                     smaller than the rounds it replaces.",
                    settings.budget.target_tokens
                )),
            )
            .await;
        }
        Err(error) => {
            record_error(session, resp_tx, name, args, error).await;
        }
    }
}

pub(crate) async fn retry(env: SlashEnv<'_>, name: &str, args: &str, _parts: &[&str]) {
    let SlashEnv {
        config,
        agent,
        resp_tx,
        session,
        lifecycle,
        ..
    } = env;
    if lifecycle.is_running().await {
        record_command(
            session,
            resp_tx,
            name,
            args,
            CommandResult::Text("Cannot retry while a round is already running.".to_string()),
        )
        .await;
        return;
    }
    // `/retry` exists to let a stopped round finish itself
    // it resumes the parked round with the same number
    // and an unbroken turn sequence. It is deliberately a no-op for
    // a round that completed naturally — re-sending a finished
    // round's history would mint a new round and duplicate the
    // assistant's answer, so without an armed resume point there is
    // simply nothing to do.
    let Some(point) = session.retry_pending().await else {
        record_command(
            session,
            resp_tx,
            name,
            args,
            CommandResult::Text("Nothing to retry — the last round already completed.".to_string()),
        )
        .await;
        return;
    };
    // A newer round (or a thread switch) retires the point; a stale point for
    // an older round must never resurrect a round the session has
    // moved past.
    if point.round != session.round_counter().await {
        if let Err(error) = session.clear_retry_pending().await {
            tracing::warn!(%error, "could not clear stale retry point");
        }
        record_command(
            session,
            resp_tx,
            name,
            args,
            CommandResult::Text("Nothing to retry — the last round already completed.".to_string()),
        )
        .await;
        return;
    }
    if refuse_if_no_provider(resp_tx, agent, session, &session.id().await).await {
        return;
    }
    record_invocation(session, name, args).await;
    crate::handlers::handlers_chat::start_turn(
        crate::handlers::handlers_chat::ChatEnv {
            agent,
            session,
            lifecycle,
            tx: resp_tx,
            config,
        },
        RoundInput::resume(point),
        None,
    )
    .await;
}

/// Handle `/provider [list | approve <id> | revoke <id> | reload]`.
pub(crate) async fn provider(env: SlashEnv<'_>, name: &str, args: &str, parts: &[&str]) {
    let session = env.session;
    let resp_tx = env.resp_tx;
    let verb = parts.get(1).copied().unwrap_or("list");
    let now_s = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);

    match verb {
        "list" => {
            let registry = nuo_plugin_host::provider_plugins::ProviderPluginRegistry::load();
            let mut lines = Vec::new();
            if registry.plugins.is_empty() {
                lines.push(
                    "Installed Provider Plugins: none (install into $XDG_CONFIG_HOME/nuo-server/providers/<id>/)."
                        .to_string(),
                );
            } else {
                lines.push(format!(
                    "Installed Provider Plugins ({}):",
                    registry.plugins.len()
                ));
                for (id, plugin) in &registry.plugins {
                    let admission =
                        nuo_plugin_host::provider_plugins::check_provider_plugin_admission(
                            session.persistence(),
                            plugin,
                            now_s,
                        );
                    let hooks = plugin
                        .manifest
                        .wasm
                        .as_ref()
                        .map(|w| {
                            w.hooks
                                .iter()
                                .map(|h| h.as_str())
                                .collect::<Vec<_>>()
                                .join(",")
                        })
                        .unwrap_or_else(|| "declarative".to_string());
                    let transport_note = if plugin.manifest.transport.is_standard() {
                        String::new()
                    } else {
                        ", transport: custom".to_string()
                    };
                    lines.push(format!(
                        "- {id} ({}) [hooks: {hooks}{transport_note}, admission: {}]",
                        plugin.manifest.root_url,
                        admission.as_str()
                    ));
                }
            }
            record_command(
                session,
                resp_tx,
                name,
                args,
                nuo_protocol::CommandResult::Text(lines.join("\n")),
            )
            .await;
        }
        "reload" => {
            nuo_plugin_host::provider::init_provider_plugins();
            let count = nuo_plugin_host::provider_plugins::ProviderPluginRegistry::load()
                .plugins
                .len();
            record_command(
                session,
                resp_tx,
                name,
                args,
                nuo_protocol::CommandResult::Text(format!(
                    "Reloaded {count} installed Provider Plugin(s)."
                )),
            )
            .await;
        }
        "approve" | "revoke" => {
            let Some(plugin_id) = parts.get(2).copied().filter(|s| !s.is_empty()) else {
                record_error(
                    session,
                    resp_tx,
                    name,
                    args,
                    format!("Usage: `/provider {verb} <plugin-id>`"),
                )
                .await;
                return;
            };
            let Some(plugin) =
                nuo_plugin_host::provider_plugins::ProviderPluginRegistry::load_one(plugin_id)
            else {
                record_error(
                    session,
                    resp_tx,
                    name,
                    args,
                    format!("No installed Provider Plugin named `{plugin_id}`."),
                )
                .await;
                return;
            };
            let res = if verb == "approve" {
                nuo_plugin_host::provider_plugins::approve_provider_plugin(
                    session.persistence(),
                    &plugin,
                    now_s,
                )
            } else {
                nuo_plugin_host::provider_plugins::deny_provider_plugin(
                    session.persistence(),
                    &plugin,
                )
            };
            if let Err(error) = res {
                record_error(session, resp_tx, name, args, error).await;
                return;
            }
            nuo_plugin_host::provider::init_provider_plugins();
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
                nuo_protocol::CommandResult::Text(format!(
                    "{verb_past} Provider Plugin `{plugin_id}` (digest: {}…).",
                    &plugin.content_digest[..plugin.content_digest.len().min(12)]
                )),
            )
            .await;
        }
        other => {
            record_error(
                session,
                resp_tx,
                name,
                args,
                format!(
                    "Unknown `/provider` subcommand `{other}`. Use `list`, `approve <id>`, `revoke <id>`, or `reload`."
                ),
            )
            .await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::manual_fold_refusal;

    /// `/compact` folds a *settled* window. While a round is live the window and
    /// its committed cursor are both moving, so the handler must refuse rather
    /// than fold a prefix the running round is still appending to. The words
    /// matter too: the refusal has to name the automatic path (so the user knows
    /// the round is not leaving them unprotected) and the escape (`Esc`).
    #[test]
    fn a_manual_fold_refuses_a_running_round_and_names_the_way_out() {
        let refusal = manual_fold_refusal(true).expect("a live round must be refused");
        assert!(
            refusal.contains("Esc"),
            "the escape must be discoverable: {refusal}"
        );
        assert!(
            refusal.contains("crosses the gate"),
            "the refusal must say the round compacts itself: {refusal}"
        );
        assert!(
            manual_fold_refusal(false).is_none(),
            "an idle session folds on demand"
        );
    }
}
