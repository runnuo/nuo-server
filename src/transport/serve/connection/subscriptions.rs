//! Connection-local subscriptions own the forwarder and human availability together.
use super::super::notice::workspace_trust_notice;
use super::{
    BoxWireSink, PendingDelta, STREAM_COALESCE_WINDOW, flush_delta, non_ready_refusal, queue_delta,
    send_delta, send_error, send_error_with_code, take_delta,
};
use crate::hosting::registry::is_schedule_notice;
use futures::SinkExt;
use nuo_protocol::{AgentRequest, AgentResponse, ThreadTarget, wire::Wire};
use tokio::sync::broadcast;

impl Drop for SubscribedThread {
    fn drop(&mut self) {
        self.forwarder.abort();
    }
}

/// One thread subscribed on a multiplexed client connection.
struct SubscribedThread {
    _attachment: nuo_agent::HumanAttachment,
    handle: crate::hosting::registry::AttachHandle,
    forwarder: tokio::task::JoinHandle<()>,
    /// Unique forwarder identity, stable across a thread rename.
    generation: u64,
    last_review: Option<String>,
}

struct HydratedThread {
    id: String,
    rx: broadcast::Receiver<AgentResponse>,
    ready: bool,
}

/// Multiplexed event delivered from any subscribed thread's broadcast stream
/// to the connection writer loop.
pub(super) enum MuxEvent {
    Response {
        generation: u64,
        response: Box<AgentResponse>,
    },
    Lagged {
        generation: u64,
        skipped: u64,
    },
    Closed {
        generation: u64,
    },
}

fn spawn_thread_forwarder(
    generation: u64,
    thread: HydratedThread,
    mux_tx: tokio::sync::mpsc::Sender<MuxEvent>,
    replay: impl Future<Output = Option<AgentResponse>> + Send + 'static,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let HydratedThread {
            mut rx, mut ready, ..
        } = thread;
        // Warm attaches have already sent Ready. Cold attaches must first
        // forward the initial snapshot and Ready from the build task. Poll
        // the one-shot lookup alongside live traffic, never on the writer.
        let mut replay = Some(Box::pin(replay));
        loop {
            let next = if ready && let Some(lookup) = &mut replay {
                tokio::select! {
                    event = rx.recv() => event,
                    notice = lookup => {
                        replay = None;
                        let Some(notice) = notice else { continue };
                        Ok(notice)
                    }
                }
            } else {
                rx.recv().await
            };
            match next {
                Ok(response) => {
                    if !ready
                        && matches!(&response, AgentResponse::ThreadPhase(update)
                        if matches!(update.phase, nuo_protocol::ThreadPhase::Ready))
                    {
                        ready = true;
                    }
                    if mux_tx
                        .send(MuxEvent::Response {
                            generation,
                            response: Box::new(response),
                        })
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
                Err(broadcast::error::RecvError::Lagged(skipped)) => {
                    if mux_tx
                        .send(MuxEvent::Lagged {
                            generation,
                            skipped,
                        })
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
                Err(broadcast::error::RecvError::Closed) => {
                    let _ = mux_tx.send(MuxEvent::Closed { generation }).await;
                    break;
                }
            }
        }
    })
}

/// Subscribe a resolved thread handle onto `wire_sink`, sending
/// `Wire::Subscribed`, accounting the human channel posture, and emitting the
/// authoritative snapshot + readiness transition (`[INV-ATTACH-04]`).
async fn hydrate_subscribed_thread(
    wire_sink: &mut BoxWireSink,
    handle: &crate::hosting::registry::AttachHandle,
    request_id: u64,
    generation: u64,
) -> Result<Option<HydratedThread>, String> {
    // Subscribe before reading any cached state: anything the build task or the
    // live driver publishes from here on is buffered for this connection.
    // `[INV-ATTACH-04]`: the authoritative snapshot precedes `Ready`.
    let (phase, rx) = handle.subscribe();
    let session_id = handle.session_id().await;

    wire_sink
        .send(Wire::Subscribed {
            request_id,
            thread_id: session_id.clone(),
            generation,
            phase: phase.clone(),
        })
        .await
        .map_err(|e| format!("send thread subscribed: {e}"))?;

    let after_attach = handle.human_channel().effective();
    tracing::info!(
        session_id = %session_id,
        effective = ?after_attach,
        "nuo server: human channel accounted"
    );

    // A failure may precede receiver creation. Replay it explicitly. While
    // preparing, only the promotion broadcast may announce snapshot + Ready.
    if matches!(phase, nuo_protocol::ThreadPhase::Failed { .. }) {
        wire_sink
            .send(Wire::Response {
                thread_id: session_id.clone(),
                generation,
                response: AgentResponse::ThreadPhase(nuo_protocol::ThreadPhaseUpdate {
                    thread_id: session_id.clone(),
                    phase,
                }),
            })
            .await
            .map_err(|e| format!("send failure phase: {e}"))?;
        return Ok(None);
    }
    if matches!(phase, nuo_protocol::ThreadPhase::Ready)
        && let Some(snapshot) = handle.snapshot().await
    {
        let trust_notice = (after_attach
            != nuo_protocol::human_request::HumanChannelPosture::Interactive)
            .then(|| {
                snapshot
                    .harness_state
                    .as_ref()
                    .filter(|harness| harness.workspace_security.needs_review())
                    .map(|harness| workspace_trust_notice(&session_id, &harness.workspace_security))
            })
            .flatten();
        wire_sink
            .send(Wire::Response {
                thread_id: session_id.clone(),
                response: AgentResponse::ThreadSnapshot(Box::new(snapshot)),
                generation,
            })
            .await
            .map_err(|e| format!("send thread snapshot: {e}"))?;
        // A client cannot answer a gate from a pipe; surface the trust posture
        // passively for non-interactive attaches.
        if let Some(response) = trust_notice {
            wire_sink
                .send(Wire::Response {
                    thread_id: session_id.clone(),
                    response,
                    generation,
                })
                .await
                .map_err(|e| format!("send trust notice: {e}"))?;
        }
        // `Ready` is a *transition* the client gates on; it is deliberately not
        // inferred from `Subscribed`'s phase cell, so the snapshot can never
        // race past it.
        wire_sink
            .send(Wire::Response {
                thread_id: session_id.clone(),
                response: AgentResponse::ThreadPhase(nuo_protocol::ThreadPhaseUpdate {
                    thread_id: session_id.clone(),
                    phase: nuo_protocol::ThreadPhase::Ready,
                }),
                generation,
            })
            .await
            .map_err(|e| format!("send ready phase: {e}"))?;
    }

    Ok(Some(HydratedThread {
        id: session_id,
        rx,
        ready: matches!(phase, nuo_protocol::ThreadPhase::Ready),
    }))
}

/// Events are stamped by the producing forwarder. Queued events from a
/// retired subscription can never be attributed to its replacement.
#[derive(Default)]
pub(super) struct SubscriptionTable {
    entries: std::collections::HashMap<String, SubscribedThread>,
    routes: std::collections::HashMap<u64, String>,
    last_generation: u64,
}

impl SubscriptionTable {
    pub(super) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
    pub(super) async fn preview_skill(&self, id: &str, name: &str) -> Result<String, String> {
        let sub = self.get(id).ok_or("Preview requires a subscribed thread")?;
        let preview = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            sub.handle.preview_skill(name),
        )
        .await
        .map_err(|_| "Skill preview timed out")??;
        serde_json::to_string(&preview).map_err(|_| "Unable to encode skill preview".into())
    }

    fn get(&self, id: &str) -> Option<&SubscribedThread> {
        self.entries.get(id)
    }
    fn get_mut(&mut self, id: &str) -> Option<&mut SubscribedThread> {
        self.entries.get_mut(id)
    }
    fn insert(&mut self, id: String, sub: SubscribedThread) {
        self.remove(&id);
        self.routes.insert(sub.generation, id.clone());
        self.entries.insert(id, sub);
    }
    fn resolve_key(&self, generation: &u64) -> Option<String> {
        self.routes.get(generation).cloned()
    }
    pub(super) fn unsubscribe(&mut self, id: &str) {
        self.remove(id);
    }
    fn remove(&mut self, id: &str) -> Option<SubscribedThread> {
        let sub = self.entries.remove(id)?;
        self.routes.remove(&sub.generation);
        Some(sub)
    }
    fn rekey(&mut self, previous: &str, next: String) {
        if let Some(mut sub) = self.remove(previous) {
            sub.last_review = None;
            self.insert(next, sub);
        }
    }
}

pub(super) enum MuxControl {
    Continue,
    Stop(Result<(), String>),
}

/// A session may have been re-keyed while its lookup was awaiting storage.
/// Coalesce a live review and its attach-time replay on this subscription only.
fn accept_notice(
    route: &str,
    thread_id: &str,
    notice: &nuo_protocol::AgentNotice,
    last_review: &mut Option<String>,
) -> bool {
    if notice.kind != nuo_protocol::NoticeKind::ReviewAlert || !is_schedule_notice(&notice.id) {
        return true;
    }
    if route != thread_id || last_review.as_ref() == Some(&notice.id) {
        return false;
    }
    *last_review = Some(notice.id.clone());
    true
}

pub(super) async fn handle_mux_event(
    event: Option<MuxEvent>,
    subs: &mut SubscriptionTable,
    wire_sink: &mut BoxWireSink,
    pending_delta: &mut Option<PendingDelta>,
    flush_deadline: &mut Option<tokio::time::Instant>,
) -> MuxControl {
    match event {
        Some(MuxEvent::Response {
            generation,
            response,
        }) => {
            let Some(mut route) = subs.resolve_key(&generation) else {
                return MuxControl::Continue;
            };
            let response = *response;
            if let AgentResponse::Round {
                thread_id,
                scope:
                    nuo_protocol::RoundScope::Session {
                        event: nuo_protocol::RoundEvent::Notice(notice),
                    },
            } = &response
                && let Some(sub) = subs.get_mut(&route)
                && !accept_notice(&route, thread_id, notice, &mut sub.last_review)
            {
                return MuxControl::Continue;
            }
            // Track in-place session re-keying (`/new`, `/resume`, `/fork`).
            match &response {
                AgentResponse::ConversationCleared {
                    previous_id,
                    thread_id,
                }
                | AgentResponse::ConversationReplaced {
                    previous_id,
                    thread_id,
                    ..
                } if previous_id != thread_id => {
                    if &route != previous_id {
                        return MuxControl::Continue;
                    }
                    route = thread_id.clone();
                    subs.rekey(previous_id, route.clone());
                }
                _ => {}
            }

            if matches!(
                &response,
                AgentResponse::Exit
                    | AgentResponse::ThreadPhase(nuo_protocol::ThreadPhaseUpdate {
                        phase: nuo_protocol::ThreadPhase::Failed { .. },
                        ..
                    })
            ) {
                // The handle itself owns a broadcast sender. Waiting for
                // Closed would retain both the session and its human lease.
                subs.remove(&route);
            }
            match take_delta(response) {
                Ok((thread_id, context, kind, text)) => {
                    if thread_id != route {
                        return MuxControl::Stop(Err("delta does not match subscription".into()));
                    }
                    if let Some(displaced) =
                        queue_delta(pending_delta, thread_id, generation, context, kind, text)
                        && let Err(e) = send_delta(wire_sink, displaced).await
                    {
                        return MuxControl::Stop(Err(e));
                    }
                    if flush_deadline.is_none() {
                        *flush_deadline =
                            Some(tokio::time::Instant::now() + STREAM_COALESCE_WINDOW);
                    }
                }
                Err(response) => {
                    if let Err(e) = flush_delta(wire_sink, pending_delta).await {
                        return MuxControl::Stop(Err(e));
                    }
                    *flush_deadline = None;
                    if let Err(e) = wire_sink
                        .send(Wire::Response {
                            thread_id: route,
                            response,
                            generation,
                        })
                        .await
                    {
                        return MuxControl::Stop(Err(format!("wire send: {e}")));
                    }
                }
            }
            MuxControl::Continue
        }
        Some(MuxEvent::Lagged {
            generation,
            skipped,
        }) => {
            if let Err(e) = flush_delta(wire_sink, pending_delta).await {
                return MuxControl::Stop(Err(e));
            }
            *flush_deadline = None;
            let Some(key) = subs.resolve_key(&generation) else {
                return MuxControl::Continue;
            };
            tracing::warn!(
                thread_id = %key,
                skipped,
                "nuo server: client lagged; re-anchoring from snapshot"
            );
            if let Some(sub) = subs.get_mut(&key) {
                let generation = sub.generation;
                if let Some(snapshot) = sub.handle.snapshot().await {
                    if let Err(e) = wire_sink
                        .send(Wire::Response {
                            thread_id: key.clone(),
                            response: AgentResponse::ThreadSnapshot(Box::new(snapshot)),
                            generation,
                        })
                        .await
                    {
                        return MuxControl::Stop(Err(format!("wire send lag snapshot: {e}")));
                    }
                    if let Err(e) = wire_sink
                        .send(Wire::Response {
                            thread_id: key.clone(),
                            response: AgentResponse::ThreadPhase(nuo_protocol::ThreadPhaseUpdate {
                                thread_id: key,
                                phase: nuo_protocol::ThreadPhase::Ready,
                            }),
                            generation,
                        })
                        .await
                    {
                        return MuxControl::Stop(Err(format!("wire send lag ready: {e}")));
                    }
                }
            }
            MuxControl::Continue
        }
        Some(MuxEvent::Closed { generation }) => {
            if let Err(e) = flush_delta(wire_sink, pending_delta).await {
                return MuxControl::Stop(Err(e));
            }
            *flush_deadline = None;
            if let Some(key) = subs.resolve_key(&generation) {
                subs.remove(&key);
            }
            MuxControl::Continue
        }
        None => {
            let _ = flush_delta(wire_sink, pending_delta).await;
            MuxControl::Stop(Ok(()))
        }
    }
}

pub(super) struct MuxEnv<'a> {
    pub(super) client_posture: nuo_protocol::human_request::HumanChannelPosture,
    pub(super) registry: &'a crate::hosting::registry::ThreadRegistry,
    pub(super) mux_tx: &'a tokio::sync::mpsc::Sender<MuxEvent>,
}

pub(super) async fn handle_subscribe_frame(
    request_id: u64,
    target: ThreadTarget,
    sub_project: Option<std::path::PathBuf>,
    env: &MuxEnv<'_>,
    subs: &mut SubscriptionTable,
    wire_sink: &mut BoxWireSink,
) -> MuxControl {
    // Explicit non-ready admission ( `[INV-SRVPHASE-03]`): never queue
    // `Subscribe` silently behind opaque timeouts.
    if let Some((code, message)) = non_ready_refusal(&env.registry.server_phase()) {
        if let Err(e) =
            send_error_with_code(wire_sink, Some(request_id), &message, Some(code)).await
        {
            return MuxControl::Stop(Err(e));
        }
        return MuxControl::Continue;
    }

    match env.registry.resolve(target, sub_project.as_deref()).await {
        crate::hosting::registry::ResolveOutcome::Welcome(new_handle) => {
            let tid = new_handle.session_id().await;
            // Subscribe a new receiver before reading the snapshot. Retire
            // the previous forwarder and its human-channel hold exactly once.
            let Some(generation) = subs.last_generation.checked_add(1) else {
                return MuxControl::Stop(Err("subscription generation exhausted".into()));
            };
            subs.last_generation = generation;
            let attachment = new_handle.human_channel().attach(env.client_posture);
            subs.remove(&tid);
            match hydrate_subscribed_thread(wire_sink, &new_handle, request_id, generation).await {
                Ok(None) => return MuxControl::Continue,
                Ok(Some(thread)) => {
                    let new_tid = thread.id.clone();
                    let registry = env.registry.clone();
                    let handle = new_handle.clone();
                    let id = new_tid.clone();
                    let forwarder = spawn_thread_forwarder(
                        generation,
                        thread,
                        env.mux_tx.clone(),
                        async move { registry.schedule_on_attach(&id, &handle).await },
                    );
                    subs.insert(
                        new_tid,
                        SubscribedThread {
                            _attachment: attachment,
                            handle: new_handle,
                            forwarder,
                            generation,
                            last_review: None,
                        },
                    );
                }
                Err(e) => return MuxControl::Stop(Err(e)),
            }
        }
        crate::hosting::registry::ResolveOutcome::Pick { sessions } => {
            if let Err(e) = wire_sink
                .send(Wire::Pick {
                    request_id,
                    threads: sessions,
                })
                .await
            {
                return MuxControl::Stop(Err(format!("send pick: {e}")));
            }
        }
        crate::hosting::registry::ResolveOutcome::Refused { message, code } => {
            if let Err(e) = send_error_with_code(wire_sink, Some(request_id), &message, code).await
            {
                return MuxControl::Stop(Err(e));
            }
        }
    }
    MuxControl::Continue
}

/// End the exact subscribed instance. The registry broadcasts Exit to all
/// watchers, including the caller. Only the ordinary dispatcher drains events.
pub(super) async fn handle_end_thread(
    target_id: &str,
    registry: &crate::hosting::registry::ThreadRegistry,
    subs: &SubscriptionTable,
    wire_sink: &mut BoxWireSink,
) -> Result<(), String> {
    let Some(sub) = subs.get(target_id) else {
        return send_error(wire_sink, None, "EndThread requires an active subscription").await;
    };
    if let Err(message) = registry.end_subscription(target_id, &sub.handle).await {
        return send_error(wire_sink, None, &message).await;
    }
    Ok(())
}

pub(super) async fn forward_thread_request(
    target_id: &str,
    request: AgentRequest,
    subs: &SubscriptionTable,
    wire_sink: &mut BoxWireSink,
) {
    // These payloads address the receiving driver's queue. Lookup verbs
    // such as QueryTokenUsage may intentionally refer to another thread.
    if let AgentRequest::Steer { thread_id, .. }
    | AgentRequest::CancelSteer { thread_id, .. }
    | AgentRequest::FollowUp { thread_id, .. }
    | AgentRequest::QueueRemove { thread_id, .. }
    | AgentRequest::QueueClear { thread_id }
    | AgentRequest::QueueReorder { thread_id, .. }
    | AgentRequest::QueueSnapshot { thread_id }
    | AgentRequest::QueuePaused { thread_id, .. } = &request
        && thread_id != target_id
    {
        let _ = send_error_with_code(
            wire_sink,
            None,
            "queue target differs from request address",
            Some("invalid_frame"),
        )
        .await;
        return;
    }
    let Some(sub) = subs.get(target_id) else {
        tracing::warn!(
            target = %target_id,
            "nuo server: request addressed to unsubscribed thread"
        );
        let _ = send_error(wire_sink, None, "request requires an active subscription").await;
        return;
    };
    let req_tx = sub.handle.req_tx();
    match req_tx.try_send(request) {
        Ok(()) => {}
        Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => {
            tracing::warn!("nuo server: session request queue full, shedding load");
            let err = Wire::Error {
                request_id: None,
                message: "server session request queue is full (server busy)".to_string(),
                code: Some("server_busy".to_string()),
            };
            let _ = wire_sink.send(err).await;
        }
        Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => {
            tracing::warn!(
                target = %target_id,
                "nuo server: session driver channel closed"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nuo_protocol::{AgentNotice, NoticeKind, NoticeSeverity, NoticeSource, RoundEvent};
    use std::time::Duration;

    fn review() -> AgentNotice {
        AgentNotice::new(
            NoticeKind::ReviewAlert,
            NoticeSeverity::Info,
            "update",
            NoticeSource::Harness,
        )
    }

    #[test]
    fn rekey_rejects_old_notices_and_live_replay_races_are_coalesced_per_subscriber() {
        let mut notice = review();
        notice.id = "scout/news/1".into();
        let mut last = None;
        assert!(!accept_notice("new", "previous", &notice, &mut last));
        assert!(accept_notice("new", "new", &notice, &mut last));
        let unrelated = review();
        assert!(accept_notice("new", "new", &unrelated, &mut last));
        assert!(accept_notice("new", "new", &unrelated, &mut last));
        assert!(!accept_notice("new", "new", &notice, &mut last));
        assert!(accept_notice("new", "new", &notice, &mut None));
        notice.id = "schedule/news/2".into();
        assert!(!accept_notice("new", "old", &notice, &mut last));
        assert!(accept_notice("new", "new", &notice, &mut last));
        assert!(!accept_notice("new", "new", &notice, &mut last));
        notice.id = "scout/news/2".into();
        assert!(accept_notice("new", "new", &notice, &mut last));
    }

    #[tokio::test]
    async fn replay_follows_readiness_and_never_blocks_live_traffic() {
        for ready in [false, true] {
            let (events, rx) = broadcast::channel(8);
            let (mux, mut outgoing) = tokio::sync::mpsc::channel(8);
            let (release, wait) = tokio::sync::oneshot::channel();
            let thread = HydratedThread {
                id: "thread".into(),
                rx,
                ready,
            };
            let forwarder = spawn_thread_forwarder(7, thread, mux, async move {
                wait.await.unwrap();
                Some(nuo_agent::orchestration::round_response(
                    "thread",
                    RoundEvent::Notice(review()),
                ))
            });
            let mut next = async || {
                let event = tokio::time::timeout(Duration::from_secs(2), outgoing.recv())
                    .await
                    .unwrap();
                let Some(MuxEvent::Response {
                    generation: 7,
                    response,
                }) = event
                else {
                    panic!("expected a response for this subscription")
                };
                *response
            };
            let phase = |phase| {
                AgentResponse::ThreadPhase(nuo_protocol::ThreadPhaseUpdate {
                    thread_id: "thread".into(),
                    phase,
                })
            };
            if !ready {
                release.send(()).unwrap();
                events
                    .send(phase(nuo_protocol::ThreadPhase::Ready))
                    .unwrap();
                assert!(matches!(next().await, AgentResponse::ThreadPhase(_)));
            } else {
                events
                    .send(nuo_agent::orchestration::round_response(
                        "thread",
                        RoundEvent::Notice(AgentNotice::command_ack("live")),
                    ))
                    .unwrap();
                assert!(matches!(next().await, AgentResponse::Round {
                    scope: nuo_protocol::RoundScope::Session { event: RoundEvent::Notice(n) }, ..
                } if n.kind == NoticeKind::CommandAck));
                release.send(()).unwrap();
            }
            assert!(matches!(next().await, AgentResponse::Round {
                scope: nuo_protocol::RoundScope::Session { event: RoundEvent::Notice(n) }, ..
            } if n.kind == NoticeKind::ReviewAlert));
            drop(events);
            forwarder.await.unwrap();
        }
    }
}
