use nuo_protocol::AgentResponse;
/// Inform a newly attached client that project-authored configurations are
/// awaiting a human decision.
///
/// This is the **fallback**, not the primary affordance. An interactive client
/// reads the same snapshot out of the attach-sync `HarnessState` and opens the
/// pre-view gate before the composer takes input; only a client that cannot
/// answer (an autonomous attach) needs the passive escalation, because a
/// question pushed to a channel nobody reads would park the security decision
/// forever.
///
/// Trust mutation is intentionally available only through the canonical
/// `/trust` command path, which also reloads every affected consumer
/// atomically.
pub(crate) fn workspace_trust_notice(
    session_id: &str,
    snapshot: &nuo_protocol::WorkspaceSecuritySnapshot,
) -> AgentResponse {
    let round = |event: nuo_protocol::RoundEvent| AgentResponse::Round {
        thread_id: session_id.to_string(),
        scope: nuo_protocol::RoundScope::Session { event },
    };
    let awaiting = snapshot.domains_needing_review();
    let changed_desc = if awaiting.is_empty() {
        "workspace files".to_string()
    } else {
        awaiting
            .iter()
            .map(|domain| domain.label())
            .collect::<Vec<_>>()
            .join(", ")
    };

    round(nuo_protocol::RoundEvent::Notice(
        nuo_protocol::AgentNotice::trust_changed("Workspace configuration changed").with_body(
            format!(
                "Awaiting review: {changed_desc}.\n\
             Run `/trust` to approve and reload, `/trust deny` to ignore until the content \
             changes, or `/untrust` to revoke every grant for this workspace.",
            ),
        ),
    ))
}
