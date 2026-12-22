//! Session activity and reconnect state shared by all subscribers.
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic))]
pub mod monitor;
use nuo_protocol::AgentResponse;

/// Attach-time state sync buffer.
///
/// Rather than an ephemeral FIFO queue that is drained destructively by the
/// first attacher and evicts startup provider/picker state over long sessions,
/// `AttachSyncBuffer` retains latest-value state projections for each
/// attach-time event class (keys readiness, picker state, context tokens, harness state).
///
/// Every attaching client (initial attach, second attacher, or lagged reconnect)
/// receives an idempotent, non-destructive snapshot of the current state.
#[derive(Debug, Clone, Default)]
pub struct AttachSyncBuffer {
    provider_switched: Option<AgentResponse>,
    provider_keys: Option<AgentResponse>,
    provider_picker: Option<AgentResponse>,
    context_tokens: Option<AgentResponse>,
    harness_state: Option<AgentResponse>,
}

impl AttachSyncBuffer {
    pub fn new() -> Self {
        Self::default()
    }

    /// Update the buffer with an incoming response if it is an attach-sync event.
    pub fn observe(&mut self, response: &AgentResponse) {
        match response {
            AgentResponse::ProviderSwitched { .. } => {
                self.provider_switched = Some(response.clone());
            }
            AgentResponse::ProviderKeys(_) => {
                self.provider_keys = Some(response.clone());
            }
            AgentResponse::ProviderPicker(_) => {
                self.provider_picker = Some(response.clone());
            }
            AgentResponse::Round { scope, .. } => match scope.event() {
                nuo_protocol::RoundEvent::ContextTokens(_) => {
                    self.context_tokens = Some(response.clone());
                }
                nuo_protocol::RoundEvent::HarnessState(_) => {
                    self.harness_state = Some(response.clone());
                }
                _ => {}
            },
            _ => {}
        }
    }

    /// Convenience method for pushing/recording an event into the buffer.
    pub fn push(&mut self, response: AgentResponse) {
        self.observe(&response);
    }

    /// Produce a non-destructive snapshot of the buffered startup state.
    /// Order is deterministic: switched -> keys -> picker -> context tokens -> harness state.
    pub fn snapshot(&self) -> Vec<AgentResponse> {
        let mut items = Vec::with_capacity(5);
        if let Some(ref ps) = self.provider_switched {
            items.push(ps.clone());
        }
        if let Some(ref pk) = self.provider_keys {
            items.push(pk.clone());
        }
        if let Some(ref pp) = self.provider_picker {
            items.push(pp.clone());
        }
        if let Some(ref ct) = self.context_tokens {
            items.push(ct.clone());
        }
        if let Some(ref hs) = self.harness_state {
            items.push(hs.clone());
        }
        items
    }

    pub fn is_empty(&self) -> bool {
        self.provider_switched.is_none()
            && self.provider_keys.is_none()
            && self.provider_picker.is_none()
            && self.context_tokens.is_none()
            && self.harness_state.is_none()
    }

    pub fn len(&self) -> usize {
        let mut count = 0;
        if self.provider_switched.is_some() {
            count += 1;
        }
        if self.provider_keys.is_some() {
            count += 1;
        }
        if self.provider_picker.is_some() {
            count += 1;
        }
        if self.context_tokens.is_some() {
            count += 1;
        }
        if self.harness_state.is_some() {
            count += 1;
        }
        count
    }

    /// Produce a declarative SessionSnapshot from the buffered state.
    ///
    /// The attach path uses `build_full_session_snapshot`, which adds the
    /// durable transcript and ledger; this method covers the live state-sync
    /// fields that both share.
    pub fn build_session_snapshot(&self, session_id: &str) -> nuo_protocol::ThreadSnapshot {
        let (provider, model, effort, thinking) = match &self.provider_switched {
            Some(AgentResponse::ProviderSwitched {
                provider,
                model,
                effort,
                thinking,
                ..
            }) => (provider.clone(), model.clone(), effort.clone(), *thinking),
            _ => ("default".to_string(), "default".to_string(), None, None),
        };
        let provider_keys = match &self.provider_keys {
            Some(AgentResponse::ProviderKeys(k)) => Some(k.clone()),
            _ => None,
        };
        let provider_picker = match &self.provider_picker {
            Some(AgentResponse::ProviderPicker(p)) => Some(p.clone()),
            _ => None,
        };
        let context_tokens = match &self.context_tokens {
            Some(AgentResponse::Round { scope, .. }) => match scope.event() {
                nuo_protocol::RoundEvent::ContextTokens(ct) => Some(*ct),
                _ => None,
            },
            _ => None,
        };
        let harness_state = match &self.harness_state {
            Some(AgentResponse::Round { scope, .. }) => match scope.event() {
                nuo_protocol::RoundEvent::HarnessState(hs) => Some(hs.clone()),
                _ => None,
            },
            _ => None,
        };

        nuo_protocol::ThreadSnapshot {
            pricing: nuo_protocol::pricing::declared_pricing(),
            thread_id: session_id.to_string(),
            round_counter: 0,
            messages: Vec::new(),
            provider,
            model,
            effort,
            thinking,
            todos: Vec::new(),
            context_tokens,
            harness_state,
            activity: None,
            provider_picker,
            provider_keys,
            commands: Vec::new(),
            round_interrupts: Vec::new(),
            command_catalog: None,
            tool_display: std::collections::BTreeMap::new(),
            watermark_seq: 0,
        }
    }
}

/// Strip provider-only replay metadata and raw base64 image pixels from a
/// human-facing transcript before shipping it over the wire (`ThreadSnapshot`
/// / `ConversationReplaced`). Durable storage (`session.full_transcript()`) is
/// untouched; the client never renders raw `provider_meta` signatures or
/// multi-megabyte base64 image blobs, and omitting them keeps long,
/// screenshot-heavy threads well within wire frame limits.
pub fn project_transcript_for_wire(
    mut messages: Vec<nuo_protocol::Message>,
) -> Vec<nuo_protocol::Message> {
    for message in &mut messages {
        message.provider_meta = None;
        if let Some(images) = message.images.as_mut() {
            for image in images {
                image.data.clear();
            }
        }
        if let Some(view) = message.ui_view.as_mut() {
            view.strip_image_data();
        }
        if let Some(children) = message.children.take() {
            message.children = Some(project_transcript_for_wire(children));
        }
    }
    messages
}

/// Whether `response` is an attach-time state-sync event: one of the
/// startup emissions a client that attaches *after* the session began can
/// never reconstruct (active context projection, harness snapshot, key
/// readiness, picker state). These are buffered per session and replayed to
/// a new client right after the welcome so the TUI hydrates immediately.
pub fn is_attach_sync_event(response: &AgentResponse) -> bool {
    match response {
        AgentResponse::ProviderSwitched { .. }
        | AgentResponse::ProviderKeys(_)
        | AgentResponse::ProviderPicker(_) => true,
        AgentResponse::Round { scope, .. } => matches!(
            scope.event(),
            nuo_protocol::RoundEvent::ContextTokens(_) | nuo_protocol::RoundEvent::HarnessState(_)
        ),
        _ => false,
    }
}

#[cfg(test)]
mod tests;
