//! Canonical ACP collaboration and channel tools for cognitive agents.
//!
//! Exposes agent-to-agent delegation (`delegate_to_peer`, `list_peers`) and
//! agent-to-channel communication (`publish_to_channel`, `read_channel`,
//! `list_channels`, `open_channel`, `subscribe_to_channel`, `update_channel_task`) conforming to
//! [`nuo_tool_sdk::Tool`].

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use nuo_tool_sdk::{RiskProfile, Tool, ToolContext, ToolError, ToolOutput, ToolScope};
use serde_json::{Value, json};

use crate::acp::{
    AgentAddress, AgentManifest, ChannelId, DelegationBudget, Fabric, MailboxHandle, MessageIntent,
    SubscriptionMode, TaskAction,
};

tokio::task_local! {
    /// Ambient context for the currently-executing delegated task.
    ///
    /// Set by the runtime around a delegated task and read by the collaboration
    /// tools when issuing nested delegations. Using a task-local keeps this
    /// scoped to one task, so concurrent sessions cannot leak budgets into each
    /// other, and it avoids adding protocol parameters to the cognitive loop.
    static CURRENT_DELEGATION: DelegationContext;
}

/// Who asked for the task currently being executed, and with what budget.
#[derive(Debug, Clone)]
pub struct DelegationContext {
    /// Peer that delegated the in-flight task.
    pub requester: AgentAddress,
    /// Budget granted to this request, including the hop allowance already
    /// decremented for this agent.
    pub budget: DelegationBudget,
}

impl DelegationContext {
    pub fn new(requester: AgentAddress, budget: DelegationBudget) -> Self {
        Self { requester, budget }
    }

    /// Runs `future` with this delegation in scope.
    pub async fn scope<F, T>(self, future: F) -> T
    where
        F: std::future::Future<Output = T>,
    {
        CURRENT_DELEGATION.scope(self, future).await
    }

    /// The budget of the in-flight delegated task, if any.
    pub fn current_budget() -> Option<DelegationBudget> {
        CURRENT_DELEGATION.try_with(|ctx| ctx.budget).ok()
    }

    /// The peer currently awaiting our answer, if any.
    pub fn current_requester() -> Option<AgentAddress> {
        CURRENT_DELEGATION
            .try_with(|ctx| ctx.requester.clone())
            .ok()
    }
}

/// Shared wiring for ACP collaboration tools.
///
/// Holds what a tool needs to act: local address, room fabric, mailbox handle,
/// round-trip timeout, and optional direct peers.
pub struct AcpToolContext {
    pub address: AgentAddress,
    pub fabric: Option<Fabric>,
    pub handle: MailboxHandle,
    pub timeout: Duration,
    pub direct_peers: Vec<AgentManifest>,
}

impl AcpToolContext {
    pub fn new(
        address: AgentAddress,
        fabric: Option<Fabric>,
        handle: MailboxHandle,
        timeout: Duration,
        direct_peers: Vec<AgentManifest>,
    ) -> Self {
        Self {
            address,
            fabric,
            handle,
            timeout,
            direct_peers,
        }
    }

    pub fn for_fabric(
        address: AgentAddress,
        fabric: Fabric,
        handle: MailboxHandle,
        timeout: Duration,
    ) -> Self {
        Self::new(address, Some(fabric), handle, timeout, Vec::new())
    }

    pub fn for_direct_peers(
        address: AgentAddress,
        handle: MailboxHandle,
        direct_peers: Vec<AgentManifest>,
        timeout: Duration,
    ) -> Self {
        Self::new(address, None, handle, timeout, direct_peers)
    }

    async fn active_room(&self) -> std::result::Result<Option<&Fabric>, String> {
        if let Some(room) = self.fabric.as_ref() {
            let active = room.router().endpoint_for(&self.address).await;
            if !active.is_some_and(|core| Arc::ptr_eq(&core, &self.handle.core())) {
                return Err("collaboration session has ended".into());
            }
        }
        Ok(self.fabric.as_ref())
    }

    async fn board(&self) -> std::result::Result<&Fabric, String> {
        self.active_room()
            .await?
            .ok_or_else(|| "channel access requires room membership".into())
    }

    async fn resolve_peer(&self, raw: &str) -> std::result::Result<AgentAddress, String> {
        let target = AgentAddress::parse(raw)
            .map_err(|err| format!("invalid peer address `{raw}`: {err}"))?;

        if target == self.address {
            return Err("refusing to delegate to self: this would recurse without progress".into());
        }

        if let Some(room) = self.active_room().await? {
            if !room.can_delegate(&self.address, &target).await {
                let known = room
                    .peers_of(&self.address)
                    .await
                    .iter()
                    .map(|m| m.address.as_str().to_string())
                    .collect::<Vec<_>>()
                    .join(", ");
                let known = if known.is_empty() {
                    "none".to_string()
                } else {
                    known
                };
                return Err(format!(
                    "`{target}` is not a reachable peer. Known peers: {known}"
                ));
            }
        } else if !self.direct_peers.iter().any(|p| p.address == target) {
            let known = self
                .direct_peers
                .iter()
                .map(|p| p.address.as_str().to_string())
                .collect::<Vec<_>>()
                .join(", ");
            let known = if known.is_empty() {
                "none".to_string()
            } else {
                known
            };
            return Err(format!(
                "`{target}` is not a registered direct peer. Known peers: {known}"
            ));
        }

        Ok(target)
    }

    fn budget(&self) -> DelegationBudget {
        let mut budget = DelegationContext::current_budget().unwrap_or_default();
        let deadline = self.timeout.as_millis() as u64;
        budget.timeout_ms = Some(
            budget
                .timeout_ms
                .map_or(deadline, |limit| limit.min(deadline)),
        );
        budget
    }
}

/// Delegates a natural-language task to a peer agent and awaits its outcome.
pub struct DelegateToPeerTool {
    ctx: Arc<AcpToolContext>,
}

impl DelegateToPeerTool {
    pub fn new(ctx: Arc<AcpToolContext>) -> Self {
        Self { ctx }
    }

    async fn execute_internal(&self, arguments: Value) -> std::result::Result<String, String> {
        let peer_raw = arguments
            .get("peer")
            .and_then(Value::as_str)
            .ok_or_else(|| "missing required `peer`".to_string())?;
        let task = arguments
            .get("task")
            .and_then(Value::as_str)
            .ok_or_else(|| "missing required `task`".to_string())?;
        if arguments.get("thread").is_some() {
            return Err("peer delegation cannot continue a private session".into());
        }
        let target = self.ctx.resolve_peer(peer_raw).await?;
        let budget = self.ctx.budget();
        let timeout = Duration::from_millis(budget.timeout_ms.unwrap_or_default());
        let outcome = if let Some(room) = &self.ctx.fabric {
            room.request(
                &self.ctx.handle,
                &self.ctx.address,
                &target,
                task,
                Some(budget),
                timeout,
            )
            .await
        } else {
            let envelope = crate::acp::AgentEnvelope::new(
                self.ctx.address.clone(),
                target.clone(),
                MessageIntent::delegate(task),
            )
            .with_budget(budget.descend().map_err(|err| err.to_string())?);
            self.ctx
                .handle
                .request(envelope, timeout)
                .await
                .and_then(|reply| {
                    reply.outcome().ok_or_else(|| {
                        crate::acp::ProtocolError::DelegationError(
                            "unexpected delegation reply".into(),
                        )
                    })
                })
        }
        .map_err(|err| format!("delegation to `{target}` failed: {err}"))?;

        if outcome.is_resolved() {
            let text = outcome.to_natural_language();
            if let Some(sid) = outcome.session_id() {
                Ok(format!("{text}\n\n[Session thread: '{sid}']"))
            } else {
                Ok(text)
            }
        } else {
            Err(format!(
                "peer `{target}` did not complete the task: {}",
                outcome.to_natural_language()
            ))
        }
    }
}

#[async_trait]
impl Tool for DelegateToPeerTool {
    fn name(&self) -> &str {
        "delegate_to_peer"
    }

    fn description(&self) -> &str {
        "Delegate a self-contained task or question to a peer agent and wait for its reply."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "peer": {
                    "type": "string",
                    "description": "Peer agent address (e.g. `agent://local/kanban`; see `list_peers`)"
                },
                "task": {
                    "type": "string",
                    "description": "Self-contained instructions and context for the peer"
                }
            },
            "required": ["peer", "task"],
            "additionalProperties": false
        })
    }

    fn risk_profile(&self) -> RiskProfile {
        RiskProfile::NetworkAccess
    }

    fn scopes(&self) -> Vec<ToolScope> {
        vec![ToolScope::Collaboration]
    }

    async fn execute(&self, ctx: &ToolContext, arguments: Value) -> Result<ToolOutput, ToolError> {
        tokio::select! {
            biased;
            _ = ctx.cancel_token.cancelled() => Err(ToolError::cancelled(self.name())),
            outcome = self.execute_internal(arguments) => outcome
                .map(ToolOutput::success)
                .map_err(|err| ToolError::execution(self.name(), err)),
        }
    }
}

/// Lists the peer agents currently reachable in the room.
pub struct ListPeersTool {
    ctx: Arc<AcpToolContext>,
}

impl ListPeersTool {
    pub fn new(ctx: Arc<AcpToolContext>) -> Self {
        Self { ctx }
    }

    async fn execute_internal(&self, _arguments: Value) -> std::result::Result<String, String> {
        let peers: Vec<AgentManifest> = if let Some(room) = self.ctx.active_room().await? {
            room.peers_of(&self.ctx.address).await
        } else {
            self.ctx.direct_peers.clone()
        };
        if peers.is_empty() {
            return Ok("No peer agents are currently available.".into());
        }

        let mut lines = vec![format!("{} peer agent(s) available:", peers.len())];
        for manifest in peers {
            lines.push(manifest.to_prompt_summary());
            if !manifest.skills.is_empty() {
                lines.push(format!("  skills: {}", manifest.skills.join(", ")));
            }
        }
        Ok(lines.join("\n"))
    }
}

#[async_trait]
impl Tool for ListPeersTool {
    fn name(&self) -> &str {
        "list_peers"
    }

    fn description(&self) -> &str {
        "List peer agents in this room and their specialties."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {},
            "additionalProperties": false
        })
    }

    fn risk_profile(&self) -> RiskProfile {
        RiskProfile::ReadOnly
    }

    fn scopes(&self) -> Vec<ToolScope> {
        vec![ToolScope::Collaboration]
    }

    async fn execute(&self, _ctx: &ToolContext, arguments: Value) -> Result<ToolOutput, ToolError> {
        match self.execute_internal(arguments).await {
            Ok(output) => Ok(ToolOutput::success(output)),
            Err(err) => Err(ToolError::execution(self.name(), err)),
        }
    }
}

/// Publishes a message to a named channel.
pub struct PublishToChannelTool {
    ctx: Arc<AcpToolContext>,
}

impl PublishToChannelTool {
    pub fn new(ctx: Arc<AcpToolContext>) -> Self {
        Self { ctx }
    }

    async fn execute_internal(&self, arguments: Value) -> std::result::Result<String, String> {
        let raw_channel = arguments
            .get("channel")
            .and_then(Value::as_str)
            .ok_or_else(|| "missing required `channel`".to_string())?;
        let message = arguments
            .get("message")
            .and_then(Value::as_str)
            .ok_or_else(|| "missing required `message`".to_string())?;

        let channel_id = ChannelId::new(raw_channel)
            .map_err(|err| format!("invalid channel `{raw_channel}`: {err}"))?;

        let mut mentions = Vec::new();
        if let Some(list) = arguments.get("mention").and_then(Value::as_array) {
            for entry in list {
                let raw = entry
                    .as_str()
                    .ok_or_else(|| "`mention` entries must be strings".to_string())?;
                mentions.push(
                    AgentAddress::parse(raw)
                        .map_err(|err| format!("invalid mention `{raw}`: {err}"))?,
                );
            }
        }

        let room = self.ctx.board().await?;

        let (stored, notified) = match arguments.get("task") {
            Some(Value::Bool(true)) => {
                room.publish_task(&self.ctx.address, &channel_id, message, mentions)
                    .await
            }
            Some(Value::Bool(false)) | None => {
                room.publish(&self.ctx.address, &channel_id, message, mentions)
                    .await
            }
            _ => return Err("task must be a boolean".into()),
        }
        .map_err(|err| format!("publish to `{channel_id}` failed: {err}"))?;

        Ok(format!(
            "Posted to #{channel_id} as message {}; {} subscriber(s) notified.",
            stored.seq,
            notified.len()
        ))
    }
}

#[async_trait]
impl Tool for PublishToChannelTool {
    fn name(&self) -> &str {
        "publish_to_channel"
    }

    fn description(&self) -> &str {
        "Post a non-blocking message to a channel for all subscribers."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "channel": {
                    "type": "string",
                    "description": "Target channel from list_channels"
                },
                "message": {
                    "type": "string",
                    "description": "Message body"
                },
                "task": {
                    "type": "boolean",
                    "description": "Set true to post an open task for one worker to claim with update_channel_task. Tasks expire with the channel log."
                },
                "mention": {
                    "type": "array",
                    "items": {"type": "string"},
                    "description": "Peer addresses to explicitly notify"
                }
            },
            "required": ["channel", "message"],
            "additionalProperties": false
        })
    }

    fn risk_profile(&self) -> RiskProfile {
        RiskProfile::NetworkAccess
    }

    fn scopes(&self) -> Vec<ToolScope> {
        vec![ToolScope::Collaboration]
    }

    async fn execute(&self, _ctx: &ToolContext, arguments: Value) -> Result<ToolOutput, ToolError> {
        match self.execute_internal(arguments).await {
            Ok(output) => Ok(ToolOutput::success(output)),
            Err(err) => Err(ToolError::execution(self.name(), err)),
        }
    }
}

/// Atomically claim or settle existing work on a group board.
pub struct UpdateChannelTaskTool {
    ctx: Arc<AcpToolContext>,
}

#[async_trait]
impl Tool for UpdateChannelTaskTool {
    fn name(&self) -> &str {
        "update_channel_task"
    }

    fn description(&self) -> &str {
        "Claim an open task before starting work. Only its claimant can release it for reassignment or close it. Use read_channel for current status."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "channel": { "type": "string" },
                "seq": { "type": "integer", "minimum": 1 },
                "action": { "type": "string", "enum": ["claim", "release", "close"] }
            },
            "required": ["channel", "seq", "action"],
            "additionalProperties": false
        })
    }

    fn risk_profile(&self) -> RiskProfile {
        RiskProfile::NetworkAccess
    }

    fn scopes(&self) -> Vec<ToolScope> {
        vec![ToolScope::Collaboration]
    }

    async fn execute(&self, _ctx: &ToolContext, arguments: Value) -> Result<ToolOutput, ToolError> {
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Args {
            channel: ChannelId,
            seq: u64,
            action: TaskAction,
        }

        let args: Args = serde_json::from_value(arguments)
            .map_err(|err| ToolError::execution(self.name(), err.to_string()))?;
        let room = self
            .ctx
            .board()
            .await
            .map_err(|err| ToolError::execution(self.name(), err))?;
        let state = room
            .update_task(&self.ctx.address, &args.channel, args.seq, args.action)
            .await
            .map_err(|err| ToolError::execution(self.name(), err.to_string()))?;
        Ok(ToolOutput::success(format!(
            "Task {} on #{} is {state}.",
            args.seq, args.channel
        )))
    }
}

/// Reads recent messages from a channel.
pub struct ReadChannelTool {
    ctx: Arc<AcpToolContext>,
}

impl ReadChannelTool {
    pub fn new(ctx: Arc<AcpToolContext>) -> Self {
        Self { ctx }
    }

    async fn execute_internal(&self, arguments: Value) -> std::result::Result<String, String> {
        let raw_channel = arguments
            .get("channel")
            .and_then(Value::as_str)
            .ok_or_else(|| "missing required `channel`".to_string())?;
        let limit = arguments
            .get("limit")
            .and_then(Value::as_u64)
            .unwrap_or(20)
            .clamp(1, 100) as usize;

        let channel_id = ChannelId::new(raw_channel)
            .map_err(|err| format!("invalid channel `{raw_channel}`: {err}"))?;

        let room = self.ctx.board().await?;

        let after = arguments
            .get("after")
            .map(|cursor| {
                cursor
                    .as_u64()
                    .ok_or_else(|| "after must be a nonnegative sequence".to_string())
            })
            .transpose()?;
        let messages = room
            .read_page(&self.ctx.address, &channel_id, after, limit)
            .await
            .map_err(|err| err.to_string())?;
        if messages.is_empty() {
            return Ok(format!(
                "No retained entries in the requested range of #{channel_id}."
            ));
        }

        let lines: Vec<String> = messages.iter().map(|m| m.to_prompt_line()).collect();
        Ok(format!(
            "#{channel_id} ({} message(s)):\n{}",
            messages.len(),
            lines.join("\n")
        ))
    }
}

#[async_trait]
impl Tool for ReadChannelTool {
    fn name(&self) -> &str {
        "read_channel"
    }

    fn description(&self) -> &str {
        "Read recent messages from a channel."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "channel": {
                    "type": "string",
                    "description": "Channel from list_channels"
                },
                "after": {
                    "type": "integer",
                    "minimum": 0,
                    "description": "Return entries after this sequence. Use 0 to start at the oldest retained entry. Omit for the latest page."
                },
                "limit": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 100,
                    "description": "Max messages to return, newest last (default 20)"
                }
            },
            "required": ["channel"],
            "additionalProperties": false
        })
    }

    fn risk_profile(&self) -> RiskProfile {
        RiskProfile::ReadOnly
    }

    fn scopes(&self) -> Vec<ToolScope> {
        vec![ToolScope::Collaboration]
    }

    async fn execute(&self, _ctx: &ToolContext, arguments: Value) -> Result<ToolOutput, ToolError> {
        match self.execute_internal(arguments).await {
            Ok(output) => Ok(ToolOutput::success(output)),
            Err(err) => Err(ToolError::execution(self.name(), err)),
        }
    }
}

/// Lists the channels available in this room.
pub struct ListChannelsTool {
    ctx: Arc<AcpToolContext>,
}

impl ListChannelsTool {
    pub fn new(ctx: Arc<AcpToolContext>) -> Self {
        Self { ctx }
    }

    async fn execute_internal(&self, _arguments: Value) -> std::result::Result<String, String> {
        let room = self.ctx.board().await?;

        let channels = room.channels_for(&self.ctx.address).await;
        if channels.is_empty() {
            return Ok("No channels are open in this room.".into());
        }

        let mut lines = vec![format!("{} channel(s):", channels.len())];
        for channel in channels {
            let count = channel.len().await;
            let subscription = channel.subscription_of(&self.ctx.address).await;
            let status = match subscription {
                Some(sub) => format!("subscribed, {}", sub.mode.describe()),
                None => "not subscribed".to_string(),
            };
            let peers = room.visible_readers(&self.ctx.address, channel.id()).await;
            let readers = peers
                .iter()
                .map(AgentAddress::as_str)
                .collect::<Vec<_>>()
                .join(", ");
            lines.push(format!(
                "#{} — {count} message(s), {status}, visible online readers [{}]",
                channel.id(),
                readers
            ));
        }
        Ok(lines.join("\n"))
    }
}

#[async_trait]
impl Tool for ListChannelsTool {
    fn name(&self) -> &str {
        "list_channels"
    }

    fn description(&self) -> &str {
        "List authorized boards and currently reachable readers. Offline group members may read retained entries when they return."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {},
            "additionalProperties": false
        })
    }

    fn risk_profile(&self) -> RiskProfile {
        RiskProfile::ReadOnly
    }

    fn scopes(&self) -> Vec<ToolScope> {
        vec![ToolScope::Collaboration]
    }

    async fn execute(&self, _ctx: &ToolContext, arguments: Value) -> Result<ToolOutput, ToolError> {
        match self.execute_internal(arguments).await {
            Ok(output) => Ok(ToolOutput::success(output)),
            Err(err) => Err(ToolError::execution(self.name(), err)),
        }
    }
}

/// Creates a channel in this room.
pub struct OpenChannelTool {
    ctx: Arc<AcpToolContext>,
}

impl OpenChannelTool {
    pub fn new(ctx: Arc<AcpToolContext>) -> Self {
        Self { ctx }
    }

    async fn execute_internal(&self, arguments: Value) -> std::result::Result<String, String> {
        let raw = arguments
            .get("channel")
            .and_then(Value::as_str)
            .ok_or_else(|| "missing required `channel`".to_string())?;

        let channel_id =
            ChannelId::new(raw).map_err(|err| format!("invalid channel `{raw}`: {err}"))?;

        let room = self.ctx.board().await?;

        let created = room
            .create_channel(&self.ctx.address, channel_id.clone())
            .await
            .map_err(|err| err.to_string())?;
        Ok(if !created {
            format!("#{channel_id} already exists.")
        } else {
            format!("Opened #{channel_id}.")
        })
    }
}

#[async_trait]
impl Tool for OpenChannelTool {
    fn name(&self) -> &str {
        "open_channel"
    }

    fn description(&self) -> &str {
        "Create a channel under an authorized group path from list_channels (e.g. group/<id>/research)."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "channel": {
                    "type": "string",
                    "description": "Lowercase channel name using letters, digits, `-`, `_`, or `/` (e.g. `dev/frontend`)"
                }
            },
            "required": ["channel"],
            "additionalProperties": false
        })
    }

    fn risk_profile(&self) -> RiskProfile {
        RiskProfile::IdempotentMutation
    }

    fn scopes(&self) -> Vec<ToolScope> {
        vec![ToolScope::Collaboration]
    }

    async fn execute(&self, _ctx: &ToolContext, arguments: Value) -> Result<ToolOutput, ToolError> {
        match self.execute_internal(arguments).await {
            Ok(output) => Ok(ToolOutput::success(output)),
            Err(err) => Err(ToolError::execution(self.name(), err)),
        }
    }
}

/// Subscribes this agent to a channel.
pub struct SubscribeChannelTool {
    ctx: Arc<AcpToolContext>,
}

impl SubscribeChannelTool {
    pub fn new(ctx: Arc<AcpToolContext>) -> Self {
        Self { ctx }
    }

    async fn execute_internal(&self, arguments: Value) -> std::result::Result<String, String> {
        let raw = arguments
            .get("channel")
            .and_then(Value::as_str)
            .ok_or_else(|| "missing required `channel`".to_string())?;

        let mode = match arguments.get("mode").and_then(Value::as_str) {
            None => SubscriptionMode::default(),
            Some("all") => SubscriptionMode::All,
            Some("mentions_only") => SubscriptionMode::MentionsOnly,
            Some("manual") => SubscriptionMode::Manual,
            Some("filtered") => {
                let keywords: Vec<String> = arguments
                    .get("keywords")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(String::from)
                            .collect()
                    })
                    .unwrap_or_default();
                SubscriptionMode::Filtered(crate::acp::SubscriptionFilter::new(keywords))
            }
            Some(other) => {
                return Err(format!(
                    "unknown mode `{other}`; expected all, mentions_only, manual, or filtered"
                ));
            }
        };

        let channel_id =
            ChannelId::new(raw).map_err(|err| format!("invalid channel `{raw}`: {err}"))?;

        let room = self.ctx.board().await?;

        let subscription = room
            .subscribe(&self.ctx.address, &channel_id, mode)
            .await
            .map_err(|err| format!("cannot subscribe to `{channel_id}`: {err}"))?;

        Ok(format!(
            "Subscribed to #{channel_id}: {}.",
            subscription.mode.describe()
        ))
    }
}

#[async_trait]
impl Tool for SubscribeChannelTool {
    fn name(&self) -> &str {
        "subscribe_to_channel"
    }

    fn description(&self) -> &str {
        "Subscribe to a channel and configure its wakeup policy."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "channel": {
                    "type": "string",
                    "description": "Channel to subscribe to"
                },
                "mode": {
                    "type": "string",
                    "enum": ["all", "mentions_only", "manual", "filtered"],
                    "description": "Notification mode. Defaults to mentions_only."
                },
                "keywords": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Keywords to match in filtered mode."
                }
            },
            "required": ["channel"],
            "additionalProperties": false
        })
    }

    fn risk_profile(&self) -> RiskProfile {
        RiskProfile::IdempotentMutation
    }

    fn scopes(&self) -> Vec<ToolScope> {
        vec![ToolScope::Collaboration]
    }

    async fn execute(&self, _ctx: &ToolContext, arguments: Value) -> Result<ToolOutput, ToolError> {
        match self.execute_internal(arguments).await {
            Ok(output) => Ok(ToolOutput::success(output)),
            Err(err) => Err(ToolError::execution(self.name(), err)),
        }
    }
}

/// Creates the full set of ACP collaboration tools (agent-to-agent and agent-to-channel).
pub fn create_acp_tools(ctx: Arc<AcpToolContext>) -> Vec<Arc<dyn Tool>> {
    vec![
        Arc::new(DelegateToPeerTool::new(ctx.clone())),
        Arc::new(ListPeersTool::new(ctx.clone())),
        Arc::new(PublishToChannelTool::new(ctx.clone())),
        Arc::new(ReadChannelTool::new(ctx.clone())),
        Arc::new(UpdateChannelTaskTool { ctx: ctx.clone() }),
        Arc::new(ListChannelsTool::new(ctx.clone())),
        Arc::new(OpenChannelTool::new(ctx.clone())),
        Arc::new(SubscribeChannelTool::new(ctx)),
    ]
}

/// Creates the direct 1:1 agent-to-agent delegation tools only (excluding channels).
pub fn create_acp_direct_tools(ctx: Arc<AcpToolContext>) -> Vec<Arc<dyn Tool>> {
    vec![
        Arc::new(DelegateToPeerTool::new(ctx.clone())),
        Arc::new(ListPeersTool::new(ctx)),
    ]
}
