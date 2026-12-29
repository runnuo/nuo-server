//! A hosted session can answer peer consultations without accepting another
//! session's messages as operator input. Each request is isolated from the live
//! transcript, workspace, connectors, credentials, and interactive requests.

use super::*;
use crate::acp::{
    AcpToolContext, AgentAddress, AgentEnvelope, CollaborationPolicy, Fabric, LinkAction, Mailbox,
    MailboxHandle, MessageIntent, SessionIntent, create_acp_direct_tools, create_acp_tools,
};
use crate::hosting::agent_adapters::ServerSpendPolicy;
use futures::FutureExt;
use nuo_agent::SpendPolicy;
use nuo_persistence::config::CollaborationConfig;
use nuo_protocol::{
    AgentNotice, InstructionText, Message, ModelRequest, NoticeKind, NoticeSeverity, NoticeSource,
    Role, RoundEvent, pricing::NanoUsd,
};
use std::{sync::Weak, time::Duration};
use tokio::sync::watch;

const MAX_DURATION: Duration = Duration::from_secs(120);
const MAX_TASK_BYTES: usize = 32 * 1024;
const MAX_ANSWER_BYTES: usize = 128 * 1024;

pub(super) fn policy(config: &CollaborationConfig) -> CollaborationPolicy {
    CollaborationPolicy::from_sessions(&config.groups, &config.links).unwrap_or_else(|error| {
        tracing::warn!(%error, "invalid collaboration configuration, denying session links");
        CollaborationPolicy::default()
    })
}

// A new grant for the same source starts a fresh validity window. Do not
// process a delayed message from a previously revoked relationship.
type Grants = HashMap<AgentAddress, jiff::Timestamp>;

/// One receiver per hosted endpoint. The registry owns its lifetime and the
/// tool publication grant. The worker never holds the session registry alive.
pub(super) struct HostedPeer {
    address: AgentAddress,
    handle: MailboxHandle,
    agent: Weak<Agent>,
    cancel: CancellationToken,
    receiver: Arc<Mutex<Receiver>>,
    worker: Option<tokio::task::JoinHandle<()>>,
    grants: watch::Sender<Grants>,
}

impl HostedPeer {
    pub(super) fn attach(
        address: AgentAddress,
        mailbox: Mailbox,
        participant: SessionParticipant<'_>,
        database: nuo_persistence::db::PersistenceHandle,
        fabric: Fabric,
        cancel: &CancellationToken,
        events: broadcast::WeakSender<AgentResponse>,
    ) -> Self {
        let handle = mailbox.handle();
        let agent = Arc::downgrade(participant.agent);
        let cancel = cancel.clone();
        let receiver = Receiver {
            address: address.clone(),
            fabric,
            agent: agent.clone(),
            events,
            provider: participant.provider,
            mailbox,
            spend: Arc::new(ServerSpendPolicy(database)),
            spent: HashMap::new(),
        };
        Self {
            address,
            handle,
            agent,
            cancel,
            receiver: Arc::new(Mutex::new(receiver)),
            worker: None,
            grants: watch::Sender::new(Grants::new()),
        }
    }

    pub(super) fn apply(
        &mut self,
        policy: &CollaborationPolicy,
        fabric: &Fabric,
        activated_at: jiff::Timestamp,
    ) {
        let sources = policy.sources_for(&self.address, LinkAction::Delegate);
        let receive = !sources.is_empty();
        self.grants.send_modify(|grants| {
            grants.retain(|source, _| sources.contains(source));
            for source in sources {
                grants.entry(source).or_insert(activated_at);
            }
        });
        if receive && self.worker.is_none() {
            let receiver = self.receiver.clone();
            let grants = self.grants.subscribe();
            let cancel = self.cancel.clone();
            self.worker = Some(tokio::spawn(async move {
                // Only a live receive grant owns the inbox. Re-acquisition
                // after revocation waits for the previous worker to unwind.
                let mut receiver = receiver.lock().await;
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => {}
                    _ = receiver.serve(grants) => {}
                }
            }));
        } else if !receive && let Some(worker) = self.worker.take() {
            worker.abort();
        }
        let Some(agent) = self.agent.upgrade() else {
            return;
        };
        let ctx = Arc::new(AcpToolContext::for_fabric(
            self.address.clone(),
            fabric.clone(),
            self.handle.clone(),
            MAX_DURATION,
        ));
        let tools = if policy.is_group_member(&self.address) {
            create_acp_tools(ctx)
        } else if policy.can_initiate(&self.address, LinkAction::Delegate) {
            create_acp_direct_tools(ctx)
        } else {
            vec![]
        };
        agent.replace_host_tools("acp", tools);
    }
}

impl Drop for HostedPeer {
    fn drop(&mut self) {
        if let Some(worker) = self.worker.take() {
            worker.abort();
        }
        if let Some(agent) = self.agent.upgrade() {
            agent.replace_host_tools("acp", vec![]);
        }
    }
}

struct Receiver {
    address: AgentAddress,
    fabric: Fabric,
    agent: Weak<Agent>,
    events: broadcast::WeakSender<AgentResponse>,
    spend: Arc<ServerSpendPolicy>,
    spent: HashMap<String, NanoUsd>,
    provider: Arc<std::sync::RwLock<Arc<dyn nuo_protocol::Provider>>>,
    mailbox: Mailbox,
}

impl Receiver {
    // The mailbox is bounded. Process serially to bound concurrent model use,
    // and charge time spent in the inbox to the original deadline.
    async fn serve(&mut self, mut grants: watch::Receiver<Grants>) {
        while let Some(request) = self.mailbox.recv().await {
            let revoked = |active: &Grants| {
                active
                    .get(&request.source)
                    .is_none_or(|since| *since > request.created_at)
            };
            if revoked(&grants.borrow()) {
                continue;
            }
            let intent = match &request.intent {
                MessageIntent::Delegate(payload) => {
                    if !self
                        .fabric
                        .can_delegate(&request.source, &self.address)
                        .await
                    {
                        continue;
                    }
                    let call = std::panic::AssertUnwindSafe(self.consult(&request, payload));
                    // A second peer may still be authorized; revoking this
                    // source cancels only its own in-flight request.
                    let result = tokio::select! {
                        biased;
                        _ = grants.wait_for(revoked) => continue,
                        result = call.catch_unwind() => result,
                    };
                    match result {
                        Ok(Ok(text)) => MessageIntent::resolve(text),
                        Ok(Err(reason)) => MessageIntent::reject(reason),
                        Err(_) => {
                            tracing::error!(id = %request.id, "peer consultation panicked");
                            MessageIntent::reject("consultation failed")
                        }
                    }
                }
                MessageIntent::ChannelNotify(payload) => {
                    if let Some(events) = self.events.upgrade()
                        && let Some(id) = self.address.path().strip_prefix("session/")
                    {
                        // Notify users without interpreting untrusted channel
                        // content as a new instruction or starting a model run.
                        let notice = AgentNotice::new(
                            NoticeKind::ReviewAlert,
                            NoticeSeverity::Info,
                            format!(
                                "Channel {} has a new message (#{}).",
                                payload.channel, payload.seq
                            ),
                            NoticeSource::Agent,
                        );
                        let _ = events.send(nuo_agent::orchestration::round_response(
                            id,
                            RoundEvent::Notice(notice),
                        ));
                    }
                    continue;
                }
                _ => continue,
            };
            // The router revalidates the reverse link before delivering a
            // correlated result, including after a mid-request policy reload.
            if let Err(error) = self
                .fabric
                .dispatch(request.reply(self.address.clone(), intent))
                .await
            {
                tracing::debug!(id = %request.id, %error, "peer reply was not delivered");
            }
        }
    }

    async fn consult(
        &mut self,
        request: &AgentEnvelope,
        payload: &crate::acp::DelegatePayload,
    ) -> Result<String, &'static str> {
        if payload.task.trim().is_empty() || payload.task.len() > MAX_TASK_BYTES {
            return Err("empty or oversized peer task");
        }
        if payload.thread.is_some()
            || matches!(payload.session_intent, Some(SessionIntent::Continue(_)))
            || payload.context.is_some()
        {
            return Err("peer consultations accept only a self-contained task");
        }
        let budget = request.budget.unwrap_or_default();
        if budget.max_rounds == Some(0) || budget.max_tokens.is_some() {
            return Err("cannot satisfy the requested execution budget");
        }
        let elapsed = jiff::Timestamp::now().duration_since(request.created_at);
        let elapsed = Duration::from_millis(elapsed.as_millis().max(0) as u64);
        let remaining = budget
            .timeout_ms
            .map(Duration::from_millis)
            .unwrap_or(MAX_DURATION)
            .min(MAX_DURATION)
            .saturating_sub(elapsed);
        if remaining.is_zero() {
            return Err("peer task expired");
        }
        tokio::time::timeout(remaining, self.complete(&payload.task))
            .await
            .map_err(|_| "peer consultation timed out")?
    }

    async fn complete(&mut self, task: &str) -> Result<String, &'static str> {
        let agent = self.agent.upgrade().ok_or("session closed")?;
        // Pin one concrete route before checking its budget. A live model
        // switch must not charge a different connection than the one called.
        let provider = self
            .provider
            .read()
            .map_err(|_| "peer provider unavailable")?
            .clone();
        let connection = provider.provider_id();
        let model = provider.model();
        let check = self.spend.clone();
        let spent = self
            .spent
            .get(&connection)
            .copied()
            .unwrap_or(NanoUsd::ZERO);
        let (connection, model) = tokio::task::spawn_blocking(move || {
            check.check_spend_budget(&connection, &model, spent, &Default::default())?;
            Ok::<_, String>((connection, model))
        })
        .await
        .map_err(|_| "cannot check peer budget")?
        .map_err(|_| "peer budget unavailable")?;
        // Build from a fresh input set. Only the selected principal crosses
        // the consultation boundary, never the caller's session or workspace.
        let identity = agent.identity();
        let inputs = nuo_context::ContextInputs {
            identity_preamble: identity.identity_line(),
            agent_instructions: nuo_context::inputs::AgentInstructions::new(
                agent.active_role(),
                identity.directive,
            ),
            ..Default::default()
        };
        let ceiling = nuo_protocol::CompactionPolicy::default()
            .resolve(provider.model_capabilities().context_window)
            .instructions_ceiling_tokens;
        let mut plan = nuo_context::default_policy().plan_with_ceiling(&inputs, ceiling);
        plan.fixed.push(nuo_protocol::Block::new(
            "peer.scope",
            "Answer this peer consultation from the supplied text alone. You have no tools, conversation history, or authority to perform actions.",
        ));
        let instructions = nuo_protocol::render_blocks(&plan.fixed);
        if plan.rejection.is_some() || nuo_protocol::count_tokens(&instructions) > ceiling {
            return Err("peer instructions exceed the model instruction budget");
        }
        let request = ModelRequest::ephemeral(vec![Message::new(Role::User, task)])
            .with_instructions(InstructionText::new(instructions));
        let started = unix_epoch_ms();
        let response = provider
            .chat(&request)
            .await
            .map_err(|_| "peer provider failed")?;
        if let Some(usage) = response.meta.usage
            && let Some(pricing) = nuo_protocol::pricing::resolve_model_pricing(&connection, &model)
        {
            let cost = pricing
                .calculate_cost(
                    &usage,
                    nuo_protocol::pricing::RatingInstant::from_epoch_ms(started),
                )
                .amount;
            *self
                .spent
                .entry(connection.clone())
                .or_insert(NanoUsd::ZERO) += cost;
            self.spend.record_spend(&connection, &model, cost.0);
        }
        let message = response.message;
        if message.role != Role::Assistant
            || message.tool_calls.is_some_and(|calls| !calls.is_empty())
            || message.content.trim().is_empty()
            || message.content.len() > MAX_ANSWER_BYTES
        {
            return Err("invalid peer answer");
        }
        Ok(message.content)
    }
}

#[cfg(test)]
mod tests;
