use nuo_sessions::project_transcript_for_wire;
/// Build the authoritative hydration frame for one hosted session.
///
/// `[INV-ATTACH-04]`: this is the complete visible state — durable
/// transcript and command ledger included — so a late attacher never needs a
/// second frame to become correct. It is only called *after* Welcome, so its
/// local reads never delay the handshake.
pub(crate) async fn build_full_session_snapshot(
    hosted: &crate::hosting::registry::HostedThread,
) -> nuo_protocol::ThreadSnapshot {
    let session = &hosted.session;
    let session_id = session.id().await;
    let mut snapshot = {
        let buffer = hosted.sync_buffer.lock().await;
        buffer.build_session_snapshot(&session_id)
    };
    snapshot.messages = project_transcript_for_wire(session.full_transcript().await);
    snapshot.round_counter = session.round_counter().await;
    snapshot.todos = session.todos().await.items;
    snapshot.commands = session.commands().await;
    snapshot.round_interrupts = session.round_interrupts().await;
    if snapshot.provider == "default" {
        if let Some(selection) = session.provider_selection().await {
            let cfg = nuo_persistence::config::Config::load();
            let (effort, thinking) = nuo_model_routing::routing::resolve_effective_tunings(
                &cfg,
                &selection.connection,
                selection.model.as_deref(),
                Some(&selection),
            );
            snapshot.provider = selection.connection;
            snapshot.model = selection.model.unwrap_or_default();
            snapshot.effort = effort;
            snapshot.thinking = thinking;
        } else {
            snapshot.provider = hosted.initial_provider.clone();
            snapshot.model = hosted.initial_model.clone();
            snapshot.effort = hosted.initial_effort.clone();
            snapshot.thinking = hosted.initial_thinking;
        }
    }
    let workspace_security = match hosted.workspace_root.as_deref() {
        Some(root) => hosted.security.snapshot(root),
        None => nuo_protocol::WorkspaceSecuritySnapshot::new("workspace-free"),
    };
    // The trust snapshot MUST ride in the same frame that precedes `Ready`
    // (the pre-view gate is mounted from it).
    snapshot.harness_state = Some(nuo_protocol::HarnessSnapshot {
        loop_status: snapshot
            .harness_state
            .as_ref()
            .map(|harness| harness.loop_status)
            .unwrap_or(nuo_protocol::LoopStatus::Idle),
        round_counter: snapshot.round_counter,
        unattended: session.unattended().await,
        confined: hosted.shared_confinement.is_confined(),
        workspace_security,
        retry_pending: session.retry_pending().await.is_some(),
        role: session.role(),
        agent_name: hosted
            .agent_for_session_end
            .as_ref()
            .and_then(|agent| agent.active_agent_name())
            .or_else(|| session.agent_name()),
        room: session.room_config(),
        workspace: session
            .workspace()
            .map(|workspace| workspace.root.to_string_lossy().to_string()),
    });
    snapshot.command_catalog = Some(hosted.command_catalog.clone());
    if let Some(agent) = hosted.agent_for_session_end.as_ref() {
        snapshot.tool_display = agent.snapshot_tool_display();
    }
    snapshot
}
