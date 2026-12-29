//! Connection spawning, wire framing, delta coalescing, and protocol routing (control, monitor, attach).
use super::ListenerEndpoints;
use futures::{SinkExt, StreamExt};
use std::sync::Arc;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::broadcast;
use tokio_tungstenite::tungstenite::{self, handshake::server::Request};

use super::auth::{check_credentials, validate_origin};
use super::conn_table::ConnTable;
use super::options::{ServeExpose, protocol_mismatch_error};
mod subscriptions;
use super::tcp::{TcpTransport, classify};
use crate::daemon::shutdown::ShutdownGate;
use nuo_protocol::wire::{Wire, WireFrame};
use nuo_protocol::{
    AgentRequest, AgentResponse, ControlRequest, ERR_PROTOCOL_MISMATCH, ERR_SERVER_DRAINING,
    ERR_SERVER_FAILED, ERR_SERVER_NOT_READY, MonitorAction, MonitorEvent, ServerPhase,
    protocol_accepts,
};
use nuo_wire_server::wire_channel::{
    BoxWireSink, BoxWireStream, native_framed_split, websocket_split,
};
use subscriptions::{
    MuxControl, MuxEnv, MuxEvent, SubscriptionTable, forward_thread_request, handle_end_thread,
    handle_mux_event, handle_subscribe_frame,
};

/// Shared server accept context: the session registry, connection table,
/// shutdown gate, and cancellation token every accepted socket needs. One
/// instance is cloned per accept loop; `spawn_connection` takes it plus the
/// per-socket specifics (stream, token, exposure, peer).
#[derive(Clone)]
pub(crate) struct ServeCtx {
    pub(crate) registry: Arc<crate::hosting::registry::ThreadRegistry>,
    pub(crate) conns: Arc<ConnTable>,
    pub(crate) gate: Arc<ShutdownGate>,
    pub(crate) endpoints: Arc<ListenerEndpoints>,
}

const HANDSHAKE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

pub(crate) fn spawn_tcp_connection(
    stream: tokio::net::TcpStream,
    ctx: ServeCtx,
    token: Option<String>,
    expose: ServeExpose,
    peer: String,
) {
    let ServeCtx {
        registry,
        conns,
        gate,
        endpoints,
    } = ctx;
    let Some(permit) = conns.admit_tcp() else {
        return;
    };
    tokio::spawn(async move {
        let expected_token = token.as_deref();
        let Ok(classification) = tokio::time::timeout(HANDSHAKE_TIMEOUT, classify(&stream)).await
        else {
            return;
        };
        match classification {
            Ok(TcpTransport::Http) => {
                // Health responses are momentary and stateless; they stay out
                // of the drain-tracked connection table by design.
                let phase = registry.server_phase();
                let persistence_health = registry.persistence_health_snapshot();
                if let Ok(Err(e)) = tokio::time::timeout(
                    HANDSHAKE_TIMEOUT,
                    nuo_wire_server::health_http::serve(
                        stream,
                        gate.version_of_server(),
                        registry.server_id(),
                        &phase,
                        persistence_health.as_ref(),
                        expected_token,
                    ),
                )
                .await
                {
                    tracing::debug!(%peer, error=%e, "nuo server: http error");
                }
            }
            Ok(TcpTransport::WebSocket) => {
                spawn_connection(
                    permit,
                    stream,
                    ServeCtx {
                        registry,
                        conns,
                        gate,
                        endpoints,
                    },
                    token,
                    expose,
                    peer,
                );
            }
            Err(e) => {
                tracing::debug!(%peer, error=%e, "nuo server: transport classify failed");
            }
        }
    });
}

/// Spawn one connection task, registered in the connection table for the
/// drain phase. Every accepted socket funnels through here so the table can
/// never miss one; the guard unregisters on every exit path.
pub(crate) fn spawn_local_connection<S>(stream: S, ctx: ServeCtx, peer: String)
where
    S: AsyncRead + AsyncWrite + Send + 'static,
{
    let ServeCtx {
        registry,
        conns,
        gate,
        endpoints,
    } = ctx;
    let (id, conn_cancel) = conns.register();
    tokio::spawn(async move {
        let _guard = ConnGuard { conns, id };
        let (wire_sink, wire_source) = native_framed_split(stream);
        let result = tokio::select! {
            r = handle_wire_stream(wire_sink, wire_source, registry, gate, endpoints, Access::Owner) => r,
            _ = conn_cancel.cancelled() => {
                tracing::debug!(%peer, "nuo server: closing local connection for drain");
                Ok(())
            }
        };
        if let Err(e) = result {
            tracing::warn!(%peer, error=%e, "nuo server: local connection ended");
        }
    });
}

fn spawn_connection<S>(
    permit: tokio::sync::OwnedSemaphorePermit,
    stream: S,
    ctx: ServeCtx,
    token: Option<String>,
    expose: ServeExpose,
    peer: String,
) where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let ServeCtx {
        registry,
        conns,
        gate,
        endpoints,
    } = ctx;
    let (id, conn_cancel) = conns.register();
    tokio::spawn(async move {
        let _permit = permit;
        // RAII deregistration: even a panic in handle_connection unregisters.
        let _guard = ConnGuard { conns, id };
        let result = tokio::select! {
            r = handle_connection(ConnectionParams {
                stream,
                registry,
                token,
                expose,
                gate,
                endpoints,
            }) => r,
            // Draining server: cancel the connection's future.
            // The socket drops with it, closing the TCP stream; clients
            // treat the disconnect exactly like a Close frame — reconnect
            // with backoff. (Sending a graceful Close frame from *here* is
            // not possible: the WS sink is owned by the inner future.)
            _ = conn_cancel.cancelled() => {
                tracing::debug!(%peer, "nuo server: closing connection for drain");
                Ok(())
            }
        };
        if let Err(e) = result {
            tracing::warn!(%peer, error=%e, "nuo server: connection ended");
        }
    });
}

/// Unregisters a connection id on drop.
struct ConnGuard {
    conns: Arc<ConnTable>,
    id: u64,
}

impl Drop for ConnGuard {
    fn drop(&mut self) {
        self.conns.unregister(self.id);
    }
}

/// Check whether the current [`ServerPhase`] admits domain work (`[INV-SRVPHASE-03]`).
fn non_ready_refusal(phase: &ServerPhase) -> Option<(&'static str, String)> {
    match phase {
        ServerPhase::Ready | ServerPhase::Reloading => None,
        ServerPhase::Initializing { stage, detail, .. } => {
            let suffix = match detail {
                Some(nuo_protocol::StorageInitDetail::BackingUp { target_version }) => {
                    format!("backing up database before v{target_version}")
                }
                Some(nuo_protocol::StorageInitDetail::Migrating { step, total, name }) => {
                    format!("migrating database {step}/{total}: {name}")
                }
                Some(nuo_protocol::StorageInitDetail::Verifying) => {
                    "verifying database integrity".to_string()
                }
                None => stage.as_str().to_string(),
            };
            Some((
                ERR_SERVER_NOT_READY,
                format!("server is initializing ({suffix})"),
            ))
        }
        ServerPhase::Draining { reason } => Some((
            ERR_SERVER_DRAINING,
            match reason {
                Some(r) => format!("server is shutting down ({r})"),
                None => "server is shutting down".to_string(),
            },
        )),
        ServerPhase::Failed { message, .. } => {
            Some((ERR_SERVER_FAILED, format!("server failed: {message}")))
        }
    }
}

/// Process and listener management belong to the local supervisor.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Access {
    Owner,
    Authenticated,
    Anonymous,
}

async fn execute_control(
    wire_sink: &mut BoxWireSink,
    registry: &Arc<crate::hosting::registry::ThreadRegistry>,
    endpoints: &ListenerEndpoints,
    request_id: u64,
    request: ControlRequest,
    access: Access,
    subs: &SubscriptionTable,
) -> Result<(), String> {
    if matches!(
        request,
        ControlRequest::PreviewSkill { .. }
            | ControlRequest::ManageSkillPackage { .. }
            | ControlRequest::ManageBundle { .. }
            | ControlRequest::QueryPluginInventory
            | ControlRequest::ManageKnowledge { .. }
            | ControlRequest::SetupWorkflow { .. }
            | ControlRequest::ManageWorkflow { .. }
            | ControlRequest::QueryWorkflowHistory { .. }
            | ControlRequest::ActivateExtensionMember { .. }
            | ControlRequest::RemovePluginRevision { .. }
            | ControlRequest::InstallPlugin { .. }
            | ControlRequest::ApplyReviewedPlugin { .. }
            | ControlRequest::UninstallPlugin { .. }
            | ControlRequest::ApprovePlugin { .. }
            | ControlRequest::RevokePlugin { .. }
            | ControlRequest::ReloadPlugins { .. }
    ) && access != Access::Owner
    {
        return wire_sink
            .send(Wire::ControlReply {
                request_id,
                ok: false,
                thread_id: None,
                error: Some("this operation requires local IPC".into()),
                code: Some("owner_ipc_required".into()),
                payload: None,
            })
            .await
            .map_err(|e| e.to_string());
    }

    // Read-only endpoint inspection works even during startup; every other
    // control verb requires a ready/reloading server (`[INV-SRVPHASE-03]`).
    if !matches!(request, ControlRequest::GetServerEndpoints)
        && let Some((code, message)) = non_ready_refusal(&registry.server_phase())
    {
        let reply = Wire::ControlReply {
            request_id,
            ok: false,
            thread_id: None,
            error: Some(message),
            code: Some(code.to_string()),
            payload: None,
        };
        wire_sink
            .send(reply)
            .await
            .map_err(|e| format!("send control reply: {e}"))?;
        return Ok(());
    }

    let (ok, session_id, error, payload) = match request {
        ControlRequest::ManageBundle { request } => {
            let result = tokio::task::spawn_blocking(move || {
                crate::composition::bundle_receipts::manage(request)
            })
            .await
            .map_err(|e| e.to_string())?;
            match result {
                Ok(payload) => (true, None, None, Some(payload)),
                Err(e) => (false, None, Some(e), None),
            }
        }
        ControlRequest::ManageSkillPackage { request } => {
            let result = tokio::task::spawn_blocking(move || {
                crate::composition::skills_host::managed::manage(request)
            })
            .await
            .map_err(|e| e.to_string())?;
            match result {
                Ok(payload) => (true, None, None, Some(payload)),
                Err(e) => (false, None, Some(e), None),
            }
        }
        ControlRequest::PreviewSkill { thread_id, name } => {
            match subs.preview_skill(&thread_id, &name).await {
                Ok(body) => (true, Some(thread_id), None, Some(body)),
                Err(error) => (false, Some(thread_id), Some(error), None),
            }
        }
        ControlRequest::ManageWorkflow { request } => {
            match crate::schedules::manage(request, registry.as_ref()).await {
                Ok(p) => (true, None, None, Some(p)),
                Err(e) => (false, None, Some(e), None),
            }
        }
        ControlRequest::QueryWorkflowHistory { request } => {
            let result =
                tokio::task::spawn_blocking(move || crate::schedules::query_history(request))
                    .await
                    .map_err(|e| e.to_string())
                    .and_then(|inner| inner);
            match result {
                Ok(p) => (true, None, None, Some(p)),
                Err(e) => (false, None, Some(e), None),
            }
        }
        ControlRequest::ManageKnowledge { request } => {
            let result = match *request {
                nuo_protocol::knowledge::Request::Media(operation) => {
                    registry.media.manage(operation).await
                }
                nuo_protocol::knowledge::Request::Memory(operation) => {
                    crate::hosting::registry::memory::manage(registry.as_ref(), operation)
                        .await
                        .and_then(|reply| serde_json::to_string(&reply).map_err(|e| e.to_string()))
                }
                operation => {
                    let store = nuo_host::data::DataStore::new(nuo_host::paths::get().data_dir);
                    tokio::task::spawn_blocking(move || store.execute_owner(operation))
                        .await
                        .map_err(|e| e.to_string())?
                }
            };
            match result {
                Ok(payload) => (true, None, None, Some(payload)),
                Err(e) => (false, None, Some(e), None),
            }
        }
        ControlRequest::SetupWorkflow { request } => {
            match crate::schedules::setup(request, registry.as_ref()).await {
                Ok(payload) => (true, None, None, Some(payload)),
                Err(e) => (false, None, Some(e), None),
            }
        }
        action
        @ (ControlRequest::ListExtensionActions | ControlRequest::InvokeExtension { .. }) => {
            let owner = access == Access::Owner;
            let result = match action {
                _ if access == Access::Anonymous => {
                    Err("extension access requires authentication".into())
                }
                ControlRequest::InvokeExtension { invocation } => {
                    tokio::task::spawn_blocking(move || crate::schedules::invoke(invocation, owner))
                        .await
                        .map_err(|e| e.to_string())?
                }
                _ => crate::schedules::extensions(owner, registry.as_ref()).await,
            };
            match result {
                Ok(p) => (true, None, None, Some(p)),
                Err(_) if !owner => (
                    false,
                    None,
                    Some("extension action unavailable".into()),
                    None,
                ),
                Err(e) => (false, None, Some(e), None),
            }
        }
        action @ (ControlRequest::QueryPluginInventory
        | ControlRequest::ActivateExtensionMember { .. }
        | ControlRequest::RemovePluginRevision { .. }
        | ControlRequest::InstallPlugin { .. }
        | ControlRequest::ApplyReviewedPlugin { .. }
        | ControlRequest::UninstallPlugin { .. }
        | ControlRequest::ApprovePlugin { .. }
        | ControlRequest::RevokePlugin { .. }
        | ControlRequest::ReloadPlugins { .. }) => {
            let db = registry.storage.database()?.clone();
            let result = tokio::task::spawn_blocking(move || {
                nuo_plugin_host::lifecycle::manage(
                    &db,
                    action,
                    nuo_plugin_host::provider::init_provider_plugins,
                )
            })
            .await
            .map_err(|e| e.to_string())?;
            match result {
                Ok(p) => (true, None, None, Some(p)),
                Err(e) => (false, None, Some(e), None),
            }
        }

        ControlRequest::CreateThread {
            project,
            prompt,
            init_options,
        } => {
            let project_path = project
                .map(|p| p.trim().to_string())
                .filter(|p| !p.is_empty())
                .map(std::path::PathBuf::from);
            match registry
                .create_session_with_options(project_path, init_options.unwrap_or_default())
                .await
            {
                Ok(id) => {
                    if let Some(text) = prompt
                        && let Err(e) = registry.send_prompt(&id, text).await
                    {
                        tracing::warn!(session=%id,error=%e,"nuo server: create-thread prompt failed");
                    }
                    (true, Some(id), None, None)
                }
                Err(e) => (false, None, Some(e), None),
            }
        }
        ControlRequest::SendPrompt { thread_id, text } => {
            match registry.send_prompt(&thread_id, text).await {
                Ok(()) => (true, Some(thread_id), None, None),
                Err(e) => (false, None, Some(e), None),
            }
        }
        ControlRequest::Interrupt { thread_id } => match registry.interrupt(&thread_id).await {
            Ok(()) => (true, Some(thread_id), None, None),
            Err(e) => (false, None, Some(e), None),
        },
        ControlRequest::ResolvePermission {
            thread_id,
            request_id: perm_req_id,
            decision,
        } => match registry
            .resolve_permission(&thread_id, perm_req_id, decision)
            .await
        {
            Ok(()) => (true, Some(thread_id), None, None),
            Err(e) => (false, None, Some(e), None),
        },
        ControlRequest::KillThread { thread_id } => match registry.kill_session(&thread_id).await {
            Ok(()) => (true, Some(thread_id), None, None),
            Err(e) => (false, None, Some(e), None),
        },
        ControlRequest::ListThreads { filter } => match registry.history_rows(&filter).await {
            Ok(rows) => match serde_json::to_string(&rows) {
                Ok(payload) => (true, None, None, Some(payload)),
                Err(error) => (
                    false,
                    None,
                    Some(format!("encode thread listing: {error}")),
                    None,
                ),
            },
            Err(error) => (false, None, Some(error), None),
        },
        ControlRequest::StopThreads { filter, ids } => {
            let report = registry.stop_threads(filter.as_ref(), ids).await;
            match serde_json::to_string(&report) {
                Ok(payload) => (true, None, None, Some(payload)),
                Err(error) => (
                    false,
                    None,
                    Some(format!("encode stop report: {error}")),
                    None,
                ),
            }
        }
        ControlRequest::ForkBranch {
            thread_id,
            name,
            from_fact_id,
        } => {
            if let Some(hosted) = registry.get(&thread_id).await {
                let from = from_fact_id.map(nuo_protocol::FactId::from_raw);
                match hosted.session.fork_branch(name, from).await {
                    Ok(branch) => (
                        true,
                        Some(thread_id),
                        None,
                        Some(serde_json::json!({ "branch_id": branch.0 }).to_string()),
                    ),
                    Err(error) => (false, Some(thread_id), Some(error), None),
                }
            } else {
                (
                    false,
                    Some(thread_id),
                    Some("thread is not live".to_string()),
                    None,
                )
            }
        }
        ControlRequest::ListBranches { thread_id } => {
            if let Some(hosted) = registry.get(&thread_id).await {
                match hosted.session.branches().await {
                    Ok(branches) => (
                        true,
                        Some(thread_id),
                        None,
                        Some(serde_json::to_string(&branches).unwrap_or_else(|_| "[]".to_string())),
                    ),
                    Err(error) => (false, Some(thread_id), Some(error), None),
                }
            } else {
                (
                    false,
                    Some(thread_id),
                    Some("thread is not live".to_string()),
                    None,
                )
            }
        }
        ControlRequest::SwitchBranch {
            thread_id,
            branch_id,
        } => {
            if let Some(hosted) = registry.get(&thread_id).await {
                match hosted
                    .session
                    .switch_branch(nuo_protocol::BranchId::new(branch_id))
                    .await
                {
                    Ok(()) => (true, Some(thread_id), None, None),
                    Err(error) => (false, Some(thread_id), Some(error), None),
                }
            } else {
                (
                    false,
                    Some(thread_id),
                    Some("thread is not live".to_string()),
                    None,
                )
            }
        }
        ControlRequest::DeleteBranch {
            thread_id,
            branch_id,
        } => {
            if let Some(hosted) = registry.get(&thread_id).await {
                match hosted
                    .session
                    .delete_branch(nuo_protocol::BranchId::new(branch_id))
                    .await
                {
                    Ok(()) => (true, Some(thread_id), None, None),
                    Err(error) => (false, Some(thread_id), Some(error), None),
                }
            } else {
                (
                    false,
                    Some(thread_id),
                    Some("thread is not live".to_string()),
                    None,
                )
            }
        }
        ControlRequest::PurgeThreads { filter, ids } => {
            let report = registry.purge_threads(filter.as_ref(), ids).await;
            match serde_json::to_string(&report) {
                Ok(payload) => (true, None, None, Some(payload)),
                Err(error) => (
                    false,
                    None,
                    Some(format!("encode purge report: {error}")),
                    None,
                ),
            }
        }
        ControlRequest::SuspendThread { thread_id } => {
            match registry.suspend_session_control(&thread_id).await {
                Ok(()) => (true, Some(thread_id), None, None),
                Err(e) => (false, None, Some(e), None),
            }
        }
        ControlRequest::AskArchivist { text } => {
            let answer = registry.ask_archivist(text).await;
            match answer.status {
                crate::memory::service::ArchivistTurnStatus::Failed(e) => {
                    (false, None, Some(e), None)
                }
                _ => (true, None, None, Some(answer.text)),
            }
        }
        ControlRequest::GetServerEndpoints => {
            let payload = serde_json::to_string(&endpoints.report(access == Access::Owner))
                .map_err(|err| err.to_string())?;
            (true, None, None, Some(payload))
        }
        ControlRequest::GetUsageStats { event_cap } => {
            let database = registry.storage.database()?.clone();
            let report = tokio::task::spawn_blocking(move || {
                nuo_persistence::usage_stats::UsageStatsStore::new(database).report(event_cap)
            })
            .await
            .unwrap_or_default();
            match serde_json::to_string(&report) {
                Ok(payload) => (true, None, None, Some(payload)),
                Err(e) => (false, None, Some(format!("encode usage report: {e}")), None),
            }
        }
    };
    let reply = Wire::ControlReply {
        request_id,
        ok,
        thread_id: session_id,
        code: error
            .as_deref()
            .filter(|e| e.starts_with("plugin_in_use:"))
            .map(|_| "plugin_in_use".to_owned()),
        error,
        payload,
    };
    wire_sink
        .send(reply)
        .await
        .map_err(|e| format!("send control reply: {e}"))?;
    Ok(())
}

/// Consecutive streamed deltas are coalesced for this long before framing.
///
/// A provider emits a delta per SSE event — a few characters at a time. One
/// frame per delta means one JSON encode, one length prefix and one write
/// syscall per few characters. Eight milliseconds is below the perceptual
/// threshold and cuts the frame count by an order of magnitude on a normal
/// answer.
const STREAM_COALESCE_WINDOW: std::time::Duration = std::time::Duration::from_millis(8);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DeltaKind {
    Text,
    Reasoning,
}

/// One run of streamed deltas waiting to be framed.
#[derive(Debug)]
pub(crate) struct PendingDelta {
    pub(crate) thread_id: String,
    pub(crate) generation: u64,
    pub(crate) context: nuo_protocol::TurnContext,
    pub(crate) kind: DeltaKind,
    pub(crate) text: String,
}

impl PendingDelta {
    pub(crate) fn into_response(self) -> AgentResponse {
        let event = match self.kind {
            DeltaKind::Text => nuo_protocol::RoundEvent::StreamDelta(self.text),
            DeltaKind::Reasoning => nuo_protocol::RoundEvent::StreamReasoningDelta(self.text),
        };
        AgentResponse::Round {
            thread_id: self.thread_id,
            scope: nuo_protocol::RoundScope::Turn {
                context: self.context,
                event,
            },
        }
    }
}

/// Split a response into its streamable delta, or hand it back untouched.
///
/// `Err` means "not a delta" — the caller flushes the pending run first so
/// ordering is never reordered against a non-delta event.
#[allow(clippy::result_large_err)] // handing the untouched response back is the point
pub(crate) fn take_delta(
    response: AgentResponse,
) -> Result<(String, nuo_protocol::TurnContext, DeltaKind, String), AgentResponse> {
    match response {
        AgentResponse::Round {
            thread_id,
            scope: nuo_protocol::RoundScope::Turn { context, event },
        } => match event {
            nuo_protocol::RoundEvent::StreamDelta(text) => {
                Ok((thread_id, context, DeltaKind::Text, text))
            }
            nuo_protocol::RoundEvent::StreamReasoningDelta(text) => {
                Ok((thread_id, context, DeltaKind::Reasoning, text))
            }
            event => Err(AgentResponse::Round {
                thread_id,
                scope: nuo_protocol::RoundScope::Turn { context, event },
            }),
        },
        AgentResponse::Round {
            thread_id,
            scope: nuo_protocol::RoundScope::Session { event },
        } => Err(AgentResponse::Round {
            thread_id,
            scope: nuo_protocol::RoundScope::Session { event },
        }),
        other => Err(other),
    }
}

/// Append `text` to the pending run when it continues the same channel;
/// otherwise hand back the displaced run for the caller to send first.
pub(crate) fn queue_delta(
    pending: &mut Option<PendingDelta>,
    thread_id: String,
    generation: u64,
    context: nuo_protocol::TurnContext,
    kind: DeltaKind,
    text: String,
) -> Option<PendingDelta> {
    if let Some(current) = pending.as_mut()
        && current.kind == kind
        && current.thread_id == thread_id
        && current.generation == generation
        && current.context == context
    {
        current.text.push_str(&text);
        return None;
    }
    pending.replace(PendingDelta {
        thread_id,
        generation,
        context,
        kind,
        text,
    })
}

async fn send_delta(wire_sink: &mut BoxWireSink, delta: PendingDelta) -> Result<(), String> {
    let generation = delta.generation;
    wire_sink
        .send(Wire::Response {
            thread_id: delta.thread_id.clone(),
            response: delta.into_response(),
            generation,
        })
        .await
        .map_err(|e| format!("wire send: {e}"))
}

async fn flush_delta(
    wire_sink: &mut BoxWireSink,
    pending: &mut Option<PendingDelta>,
) -> Result<(), String> {
    match pending.take() {
        Some(delta) => send_delta(wire_sink, delta).await,
        None => Ok(()),
    }
}

#[allow(clippy::result_large_err)]
async fn handle_wire_stream(
    mut wire_sink: BoxWireSink,
    mut wire_source: BoxWireStream,
    registry: Arc<crate::hosting::registry::ThreadRegistry>,
    gate: Arc<ShutdownGate>,
    endpoints: Arc<ListenerEndpoints>,
    access: Access,
) -> Result<(), String> {
    let (client_protocol, client_version, client_posture, monitor_action) =
        match tokio::time::timeout(HANDSHAKE_TIMEOUT, wire_source.next())
            .await
            .map_err(|_| "timed out waiting for Hello")?
        {
            Some(Ok(WireFrame::Wire(Wire::Hello {
                protocol,
                version,
                posture,
                monitor,
            }))) => (protocol, version, posture, monitor),
            Some(Ok(WireFrame::Undecodable { envelope, detail })) => {
                send_error_with_code(
                    &mut wire_sink,
                    None,
                    &format!(
                        "could not decode the first frame{}{detail}",
                        envelope
                            .map(|tag| format!(" (envelope `{tag}`)"))
                            .unwrap_or_default()
                    ),
                    Some(nuo_protocol::ERR_PROTOCOL_MISMATCH),
                )
                .await?;
                return Ok(());
            }
            Some(Ok(WireFrame::Wire(_))) => {
                send_error(&mut wire_sink, None, "expected Hello as the first frame").await?;
                return Ok(());
            }
            Some(Err(error)) => {
                send_error(&mut wire_sink, None, &format!("bad first frame: {error}")).await?;
                return Ok(());
            }
            None => return Ok(()),
        };

    // `[INV-WIRE-04]` — exact `PROTOCOL_VERSION` match is the sole admission rule.
    if !protocol_accepts(client_protocol) {
        send_error_with_code(
            &mut wire_sink,
            None,
            &protocol_mismatch_error(client_protocol, client_version.as_deref()),
            Some(ERR_PROTOCOL_MISMATCH),
        )
        .await?;
        return Ok(());
    }

    // Subscribe to server lifecycle and (optionally) monitor diffs *before*
    // composing `ServerHello`, so no transition between snapshot and loop can
    // be missed ( `[INV-SRVPHASE-01]`, `[INV-SRVPHASE-02]`).
    let mut phase_rx = registry.subscribe_server_phase();
    let monitor_rx = if monitor_action.is_some_and(|m| m.watch) {
        Some(registry.subscribe_monitor())
    } else {
        None
    };

    let current_phase = phase_rx.borrow_and_update().clone();
    let monitor_snapshot = match monitor_action {
        Some(action) => Some(registry.monitor_snapshot(action).await),
        None => None,
    };
    let hello = Wire::ServerHello {
        server_id: registry.server_id().to_string(),
        protocol: nuo_protocol::PROTOCOL_VERSION,
        version: gate.version_of_server().to_string(),
        started_at: registry.server_started_at().await,
        phase: current_phase,
        persistence_health: registry.persistence_health_snapshot(),
        monitor: monitor_snapshot,
    };
    wire_sink
        .send(hello)
        .await
        .map_err(|e| format!("send server hello: {e}"))?;

    run_session_loop(SessionLoopParams {
        wire_sink,
        wire_source,
        registry,
        gate,
        endpoints,
        access,
        client_posture,
        monitor_action,
        phase_rx,
        monitor_rx,
    })
    .await
}

struct SessionLoopParams {
    client_posture: nuo_protocol::human_request::HumanChannelPosture,
    access: Access,
    wire_sink: BoxWireSink,
    wire_source: BoxWireStream,
    registry: Arc<crate::hosting::registry::ThreadRegistry>,
    gate: Arc<ShutdownGate>,
    endpoints: Arc<ListenerEndpoints>,
    monitor_action: Option<MonitorAction>,
    phase_rx: tokio::sync::watch::Receiver<ServerPhase>,
    monitor_rx: Option<broadcast::Receiver<MonitorEvent>>,
}

async fn recv_monitor_opt(
    rx: &mut Option<broadcast::Receiver<MonitorEvent>>,
) -> Option<Result<MonitorEvent, broadcast::error::RecvError>> {
    match rx {
        Some(rx) => Some(rx.recv().await),
        None => std::future::pending().await,
    }
}

async fn run_session_loop(params: SessionLoopParams) -> Result<(), String> {
    let SessionLoopParams {
        mut wire_sink,
        mut wire_source,
        registry,
        gate,
        endpoints,
        access,
        client_posture,
        monitor_action,
        mut phase_rx,
        mut monitor_rx,
    } = params;

    let (mux_tx, mut mux_rx) = tokio::sync::mpsc::channel::<MuxEvent>(1024);
    let mut subs = SubscriptionTable::default();
    let mut pending_delta: Option<PendingDelta> = None;
    let mut flush_deadline: Option<tokio::time::Instant> = None;
    let mut drain_latched = false;
    let mut dedicated = monitor_action.is_none();

    let drain = gate.triggered();
    tokio::pin!(drain);

    let loop_result: Result<(), String> = loop {
        tokio::select! {
            _ = tokio::time::sleep_until(
                flush_deadline.unwrap_or_else(tokio::time::Instant::now),
            ), if flush_deadline.is_some() => {
                if let Err(e) = flush_delta(&mut wire_sink, &mut pending_delta).await {
                    break Err(e);
                }
                flush_deadline = None;
            }
            _ = &mut drain, if !drain_latched => {
                drain_latched = true;
                if !registry.server_phase().is_terminal() {
                    registry.set_server_phase(ServerPhase::Draining {
                        reason: gate.reason().map(|r| r.to_string()),
                    });
                }
            }
            changed = phase_rx.changed() => {
                if changed.is_err() {
                    break Ok(());
                }
                let phase = phase_rx.borrow_and_update().clone();
                if let Err(e) = flush_delta(&mut wire_sink, &mut pending_delta).await {
                    break Err(e);
                }
                flush_deadline = None;
                let is_failed = matches!(phase, ServerPhase::Failed { .. });
                let is_draining = matches!(phase, ServerPhase::Draining { .. });
                if let Err(e) = send_monitor(&mut wire_sink, MonitorEvent::ServerPhaseChanged(phase)).await {
                    break Err(e);
                }
                // On fatal startup failure, flush and close deterministically
                // so `conns.drain_with_budget` exits immediately without racing
                // socket teardown ( `[INV-SRVPHASE-06]`).
                if is_failed || (is_draining && subs.is_empty() && monitor_action.is_some_and(|m| m.watch)) {
                    let _ = wire_sink.close().await;
                    break Ok(());
                }
            }
            Some(mon) = recv_monitor_opt(&mut monitor_rx) => {
                match mon {
                    Ok(MonitorEvent::ServerPhaseChanged(_)) => {
                        // `[INV-SRVPHASE-07]`: ServerPhaseChanged streams
                        // exclusively from `phase_rx` (watch channel).
                    }
                    Ok(event) => {
                        let include_idle = monitor_action.is_some_and(|m| m.include_idle);
                        let forward = match &event {
                            MonitorEvent::ThreadAdded(row) | MonitorEvent::ThreadUpdated(row) => {
                                include_idle || row.status.is_active()
                            }
                            _ => true,
                        };
                        if forward {
                            if let Err(e) = flush_delta(&mut wire_sink, &mut pending_delta).await {
                                break Err(e);
                            }
                            flush_deadline = None;
                            if let Err(e) = send_monitor(&mut wire_sink, event).await {
                                break Err(e);
                            }
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        tracing::warn!(skipped, "nuo server: monitor client lagged, resyncing");
                        if let Err(e) = flush_delta(&mut wire_sink, &mut pending_delta).await {
                            break Err(e);
                        }
                        flush_deadline = None;
                        if let Some(action) = monitor_action {
                            let snapshot = registry.monitor_snapshot(action).await;
                            if let Err(e) = send_monitor(&mut wire_sink, MonitorEvent::Snapshot(snapshot)).await {
                                break Err(e);
                            }
                        }
                    }
                    Err(broadcast::error::RecvError::Closed) => {
                        monitor_rx = None;
                    }
                }
            }
            mux_event = mux_rx.recv() => {
                if let MuxControl::Stop(res) = handle_mux_event(
                    mux_event,
                    &mut subs,
                    &mut wire_sink,
                    &mut pending_delta,
                    &mut flush_deadline,
                ).await {
                    break res;
                }
            }
            msg = wire_source.next() => match (std::mem::take(&mut dedicated), msg) {
                (first, Some(Ok(WireFrame::Wire(frame @ (Wire::Voice { .. } | Wire::Computer { .. }))))) => {
                    // These sessions consume one fresh connection. They must
                    // never inherit a subscription, a monitor or prior consent.
                    let refusal = if access != Access::Owner {
                        Some("owner_ipc_required")
                    } else if !first {
                        Some("dedicated_ipc_required")
                    } else if drain_latched {
                        Some(ERR_SERVER_DRAINING)
                    } else {
                        non_ready_refusal(&registry.server_phase()).map(|(code, _)| code)
                    };
                    if let Some(code) = refusal {
                        if matches!(frame, Wire::Voice { .. }) {
                            crate::voice::reject(&mut wire_sink, code).await;
                        } else {
                            crate::computer::reject(&mut wire_sink, code).await;
                        }
                    } else {
                        tokio::select! {
                            biased;
                            _ = &mut drain => {},
                            _ = async {
                                match frame {
                                    Wire::Voice { request } => crate::voice::serve(&mut wire_sink, &mut wire_source, request).await,
                                    Wire::Computer { request } => crate::computer::serve(&mut wire_sink, &mut wire_source, request).await,
                                    _ => unreachable!(),
                                }
                            } => {},
                        }
                    }
                    break Ok(());
                }
                (_, Some(Ok(WireFrame::Wire(Wire::Control { request_id, request })))) => {
                    if let Err(e) = flush_delta(&mut wire_sink, &mut pending_delta).await {
                        break Err(e);
                    }
                    flush_deadline = None;
                    if let Err(error) = execute_control(&mut wire_sink, &registry, &endpoints, request_id, request, access, &subs).await {
                        break Err(error);
                    }
                }
                (_, Some(Ok(WireFrame::Wire(Wire::Subscribe {
                    request_id,
                    target,
                    project: sub_project,
                })))) => {
                    if let Err(e) = flush_delta(&mut wire_sink, &mut pending_delta).await {
                        break Err(e);
                    }
                    flush_deadline = None;
                    let env = MuxEnv {
                        client_posture,
                        registry: &registry,
                        mux_tx: &mux_tx,
                    };
                    if let MuxControl::Stop(res) = handle_subscribe_frame(
                        request_id,
                        target,
                        sub_project,
                        &env,
                        &mut subs,
                        &mut wire_sink,
                    )
                    .await
                    {
                        break res;
                    }
                }
                (_, Some(Ok(WireFrame::Wire(Wire::Unsubscribe { thread_id })))) => {
                    if let Err(e) = flush_delta(&mut wire_sink, &mut pending_delta).await {
                        break Err(e);
                    }
                    flush_deadline = None;
                    subs.unsubscribe(&thread_id);
                }
                (_, Some(Ok(WireFrame::Wire(Wire::Request {
                    thread_id,
                    request: AgentRequest::EndThread,
                })))) => {
                    if let Err(err) = handle_end_thread(&thread_id, &registry, &subs, &mut wire_sink).await {
                        break Err(err);
                    }
                }
                (_, Some(Ok(WireFrame::Wire(Wire::Request { thread_id, request })))) => {
                    if matches!(request, AgentRequest::ToggleSkill { .. }) && access != Access::Owner {
                        send_error_with_code(&mut wire_sink, None, "skill changes require local IPC", Some("owner_ipc_required")).await?;
                    } else {
                        forward_thread_request(&thread_id, request, &subs, &mut wire_sink).await;
                    }
                }
                (_, Some(Ok(WireFrame::Undecodable { envelope, detail }))) => {
                    tracing::warn!(
                        envelope = envelope.as_deref().unwrap_or("<none>"),
                        %detail,
                        "nuo server: undecodable frame from client; connection retained"
                    );
                    if let Err(e) = send_error_with_code(&mut wire_sink,None,"invalid client frame",Some("invalid_frame")).await {break Err(e);}
                }
                (_, Some(Ok(WireFrame::Wire(_)))) => {
                    if let Err(e) = send_error_with_code(&mut wire_sink,None,"unexpected client frame",Some("invalid_frame")).await {break Err(e);}
                }
                (_, Some(Err(e))) => tracing::warn!(error = %e, "nuo server: bad wire request"),
                (_, None) => {
                    let _ = flush_delta(&mut wire_sink, &mut pending_delta).await;
                    break Ok(());
                }
            },
        }
    };

    drop(subs);
    loop_result
}

/// Everything one accepted TCP connection brings to its handshake: the socket,
/// the shared services it talks to, and the drain/cancel plumbing that owns it.
struct ConnectionParams<S> {
    stream: S,
    registry: Arc<crate::hosting::registry::ThreadRegistry>,
    token: Option<String>,
    expose: ServeExpose,
    gate: Arc<ShutdownGate>,
    endpoints: Arc<ListenerEndpoints>,
}

#[allow(clippy::result_large_err)] // One handshake path: the rejection carries the HTTP reason verbatim.
async fn handle_connection<S>(params: ConnectionParams<S>) -> Result<(), String>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let ConnectionParams {
        stream,
        registry,
        token,
        expose,
        gate,
        endpoints,
    } = params;
    let access = if token.as_ref().is_some_and(|t| !t.is_empty()) {
        Access::Authenticated
    } else {
        Access::Anonymous
    };
    // One handshake path for every TCP connection, token or not:
    // the callback is where browser-origin and Host validation live, and
    // those checks apply to unauthenticated loopback listeners too.
    let ws_stream = tokio::time::timeout(
        HANDSHAKE_TIMEOUT,
        tokio_tungstenite::accept_hdr_async(
            stream,
            move |req: &Request, mut resp: tungstenite::handshake::server::Response| {
                validate_origin(req, expose)?;
                if let Some(expected) = token.as_deref() {
                    match check_credentials(req, expected) {
                        Ok(Some(protocol)) => {
                            // The browser channel: the token arrives as
                            // a `bearer.<token>` subprotocol offer; the handshake
                            // must echo it or the browser aborts the connection.
                            if let Ok(value) = tungstenite::http::HeaderValue::from_str(&protocol) {
                                resp.headers_mut().insert(
                                    tungstenite::http::header::SEC_WEBSOCKET_PROTOCOL,
                                    value,
                                );
                            }
                        }
                        Ok(None) => {}
                        Err(rejection) => return Err(rejection),
                    }
                }
                Ok(resp)
            },
        ),
    )
    .await
    .map_err(|_| "ws handshake timed out")?
    .map_err(|e| format!("ws handshake: {e}"))?;

    let (wire_sink, wire_source) = websocket_split(ws_stream);
    handle_wire_stream(wire_sink, wire_source, registry, gate, endpoints, access).await
}

/// Send one server lifecycle / monitor stream frame.
async fn send_monitor(wire_sink: &mut BoxWireSink, event: MonitorEvent) -> Result<(), String> {
    wire_sink
        .send(Wire::Monitor { event })
        .await
        .map_err(|e| format!("send monitor event: {e}"))
}

async fn send_error(
    wire_sink: &mut BoxWireSink,
    request_id: Option<u64>,
    message: &str,
) -> Result<(), String> {
    send_error_with_code(wire_sink, request_id, message, None).await
}

/// `send_error` with a stable machine-readable `code` so clients
/// can branch on the reason instead of string-sniffing the message.
async fn send_error_with_code(
    wire_sink: &mut BoxWireSink,
    request_id: Option<u64>,
    message: &str,
    code: Option<&str>,
) -> Result<(), String> {
    wire_sink
        .send(Wire::Error {
            request_id,
            message: message.to_string(),
            code: code.map(str::to_string),
        })
        .await
        .map_err(|e| format!("send error: {e}"))
}
