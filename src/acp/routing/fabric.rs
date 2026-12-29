//! Unified communication fabric providing transport-agnostic message exchange,
//! monotonic timeline logging, directory discovery, and zero-trust peer routing.

use crate::acp::channel::id::ChannelId;
use crate::acp::channel::message::{ChannelMessage, Subscription, SubscriptionMode};
use crate::acp::channel::surface::Channel;
use crate::acp::envelope::{AgentEnvelope, DelegationBudget};
use crate::acp::error::{ProtocolError, Result};
use crate::acp::intent::{DelegationOutcome, MessageIntent};
use crate::acp::manifest::AgentManifest;
use crate::acp::routing::mailbox::MailboxHandle;
use crate::acp::routing::policy::{ChannelAccess, ChannelAction, RoutingPolicy};
use crate::acp::routing::router::AgentRouter;
use crate::acp::routing::tracker::PresenceTracker;
use crate::acp::transport::TransportSender;
use crate::acp::{AgentAddress, BoardTask, TaskAction};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::RwLock;

/// Bounds on agent-authored entries in addition to per-channel retention.
pub const MAX_BOARD_MESSAGE_BYTES: usize = 32 * 1024;
pub const MAX_BOARD_MENTIONS: usize = 64;
pub const MAX_GROUP_SUBCHANNELS: usize = 32;

/// Unified communication fabric: the single substrate connecting agents,
/// monotonic timelines, and remote gateways.
#[derive(Clone)]
pub struct Fabric {
    id: String,
    router: AgentRouter,
    manifests: Arc<RwLock<HashMap<AgentAddress, AgentManifest>>>,
    channels: Arc<RwLock<HashMap<ChannelId, Channel>>>,
    replicators: Arc<RwLock<Vec<Arc<dyn TransportSender>>>>,
    tracker: PresenceTracker,
}

impl Fabric {
    /// Creates a new communication fabric with a designated identifier.
    pub fn new(id: impl Into<String>) -> Self {
        Self::with_policy(id, Arc::new(super::CollaborationPolicy::default()))
    }

    pub fn with_policy(id: impl Into<String>, policy: Arc<dyn RoutingPolicy>) -> Self {
        Self {
            id: id.into(),
            router: AgentRouter::with_policy(policy),
            manifests: Arc::new(RwLock::new(HashMap::new())),
            channels: Arc::new(RwLock::new(HashMap::new())),
            replicators: Arc::new(RwLock::new(Vec::new())),
            tracker: PresenceTracker::new(),
        }
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    /// Access to the presence and heartbeat tracker ledger.
    pub fn tracker(&self) -> &PresenceTracker {
        &self.tracker
    }

    /// Sets the dynamic routing policy for topological access control.
    pub async fn set_routing_policy(&self, policy: Arc<dyn RoutingPolicy>) {
        self.router.set_policy(policy).await;
    }

    /// Access to the underlying router for attaching transport gateways.
    pub fn router(&self) -> &AgentRouter {
        &self.router
    }

    // -----------------------------------------------------------------
    // Directory & Discovery
    // -----------------------------------------------------------------

    /// Admits an agent by registering its manifest and returning its dedicated mailbox.
    pub async fn join(
        &self,
        manifest: AgentManifest,
        buffer: usize,
    ) -> crate::acp::routing::Mailbox {
        self.join_hosted(manifest, buffer, None).await
    }

    /// Bind the session to its host-resolved canonical workspace. An unbound
    /// member has no links under the standard collaboration policy.
    pub async fn join_hosted(
        &self,
        manifest: AgentManifest,
        buffer: usize,
        workspace: Option<PathBuf>,
    ) -> crate::acp::routing::Mailbox {
        let address = manifest.address.clone();
        // Publish the directory entry only after the route is usable.
        let mut guard = self.manifests.write().await;
        if guard.contains_key(&address) {
            self.release_membership(&address).await;
        }
        let mailbox = self
            .router
            .register_hosted(
                address.clone(),
                buffer,
                workspace.filter(|p| p.is_absolute()),
            )
            .await;
        guard.insert(address, manifest);
        mailbox
    }

    /// Connects an agent address directly without a prior manifest card.
    pub async fn register(
        &self,
        address: AgentAddress,
        buffer: usize,
    ) -> crate::acp::routing::Mailbox {
        self.router.register(address, buffer).await
    }

    /// Removes an agent from the fabric.
    pub async fn leave(&self, address: &AgentAddress) {
        // The endpoint owns both channel senders. Removing just the
        // manifest would leave the forwarding task alive on every close.
        let mut guard = self.manifests.write().await;
        self.router.unregister(address).await;
        guard.remove(address);
        self.tracker.deregister(address).await;
        self.release_membership(address).await;
    }

    async fn release_membership(&self, actor: &AgentAddress) {
        for channel in self.channels().await {
            channel.remove_member(actor).await;
        }
    }

    /// Retrieves an agent's capability manifest by address.
    pub async fn manifest_of(&self, address: &AgentAddress) -> Option<AgentManifest> {
        let guard = self.manifests.read().await;
        guard.get(address).cloned()
    }

    /// Lists manifests of other reachable agents on this fabric.
    pub async fn peers_of(&self, caller: &AgentAddress) -> Vec<AgentManifest> {
        let guard = self.manifests.read().await;
        let mut peers = Vec::new();
        for manifest in guard.values() {
            if self.can_delegate(caller, &manifest.address).await {
                peers.push(manifest.clone());
            }
        }
        peers.sort_by(|a, b| a.address.cmp(&b.address));
        peers
    }

    pub async fn can_delegate(&self, caller: &AgentAddress, target: &AgentAddress) -> bool {
        caller != target && self.router.discover(caller, target).await
    }

    /// Renders the peer directory as prompt text for a given agent.
    pub async fn render_peer_directory(&self, current_agent: &AgentAddress) -> Option<String> {
        let peers = self.peers_of(current_agent).await;
        if peers.is_empty() {
            return None;
        }
        let lines: Vec<String> = peers.iter().map(|m| m.to_prompt_summary()).collect();
        Some(lines.join("\n"))
    }

    // -----------------------------------------------------------------
    // Timelines & Channels (Monotonic Ordered Log Primitives)
    // -----------------------------------------------------------------

    /// Opens or retrieves an existing timeline/channel.
    pub async fn open_timeline(&self, id: ChannelId) -> Channel {
        self.open_channel(id).await
    }

    /// Opens or retrieves an existing channel.
    pub async fn open_channel(&self, id: ChannelId) -> Channel {
        let mut channels = self.channels.write().await;
        if let Some(existing) = channels.get(&id) {
            return existing.clone();
        }
        let channel = Channel::new(id.clone());
        channels.insert(id, channel.clone());
        channel
    }

    /// Opens a channel with a bounded retention capacity.
    pub async fn open_channel_with_capacity(&self, id: ChannelId, capacity: usize) -> Channel {
        let mut channels = self.channels.write().await;
        if let Some(existing) = channels.get(&id) {
            return existing.clone();
        }
        let channel = Channel::with_capacity(id.clone(), capacity);
        channels.insert(id, channel.clone());
        channel
    }

    /// Accesses an existing timeline by identifier.
    pub async fn timeline(&self, id: &ChannelId) -> Option<Channel> {
        self.channel(id).await
    }

    /// Accesses an existing channel by identifier.
    pub async fn channel(&self, id: &ChannelId) -> Option<Channel> {
        let guard = self.channels.read().await;
        guard.get(id).cloned()
    }

    /// Lists all active timelines / channels.
    pub async fn timelines(&self) -> Vec<Channel> {
        self.channels().await
    }

    /// Lists all active channels.
    pub async fn channels(&self) -> Vec<Channel> {
        let guard = self.channels.read().await;
        guard.values().cloned().collect()
    }

    /// Agent-facing board discovery. The host's unscoped channel handles
    /// are never supplied to a model. Materialize each group's root board
    /// lazily so an agent can discover its namespace without guessing an ID.
    pub async fn channels_for(&self, caller: &AgentAddress) -> Vec<Channel> {
        let access = self.router.channels(caller, ChannelAction::Read).await;
        if let ChannelAccess::Roots(roots) = &access {
            for id in roots {
                self.open_channel(id.clone()).await;
            }
        }
        let mut channels = self.channels().await;
        channels.retain(|c| access.allows(c.id()));
        channels.sort_by(|a, b| a.id().cmp(b.id()));
        channels
    }

    /// Expose only the intersection of discoverable peers and active
    /// readers. Offline, out-of-workspace or link-only members stay hidden.
    pub(crate) async fn visible_readers(
        &self,
        caller: &AgentAddress,
        id: &ChannelId,
    ) -> Vec<AgentAddress> {
        if self
            .authorize_channel(caller, id, ChannelAction::Read)
            .await
            .is_err()
        {
            return Vec::new();
        }
        let mut readers = Vec::new();
        for peer in self.peers_of(caller).await {
            if self
                .router
                .channels(&peer.address, ChannelAction::Read)
                .await
                .allows(id)
            {
                readers.push(peer.address);
            }
        }
        readers
    }

    async fn authorize_channel(
        &self,
        caller: &AgentAddress,
        id: &ChannelId,
        action: ChannelAction,
    ) -> Result<()> {
        if !self.router.channels(caller, action).await.allows(id) {
            return Err(ProtocolError::PolicyDenied(
                "channel outside granted scope".into(),
            ));
        }
        Ok(())
    }

    pub async fn read_channel(
        &self,
        caller: &AgentAddress,
        id: &ChannelId,
        limit: usize,
    ) -> Result<Vec<ChannelMessage>> {
        self.read_page(caller, id, None, limit).await
    }

    pub(crate) async fn read_page(
        &self,
        caller: &AgentAddress,
        id: &ChannelId,
        after: Option<u64>,
        limit: usize,
    ) -> Result<Vec<ChannelMessage>> {
        self.authorize_channel(caller, id, ChannelAction::Read)
            .await?;
        let channel = self
            .channel(id)
            .await
            .ok_or_else(|| ProtocolError::ChannelNotFound(id.to_string()))?;
        Ok(match after {
            Some(seq) => channel.messages_after(seq, limit).await,
            None => channel.recent(limit).await,
        })
    }

    /// Returns true exactly when this call created the channel.
    pub async fn create_channel(&self, caller: &AgentAddress, id: ChannelId) -> Result<bool> {
        let access = self.router.channels(caller, ChannelAction::Open).await;
        if !access.allows(&id) {
            return Err(ProtocolError::PolicyDenied(
                "channel outside granted scope".into(),
            ));
        }
        let mut channels = self.channels.write().await;
        if channels.contains_key(&id) {
            return Ok(false);
        }
        if let ChannelAccess::Roots(roots) = &access
            && let Some(root) = roots.iter().find(|root| id.is_within(root))
            && channels
                .keys()
                .filter(|channel| channel.is_within(root))
                .count()
                >= MAX_GROUP_SUBCHANNELS
        {
            return Err(ProtocolError::RoomError(
                "group channel limit reached".into(),
            ));
        }
        channels.insert(id.clone(), Channel::new(id));
        Ok(true)
    }

    /// Retrieves all subscriptions held by an agent across channels on this fabric.
    pub async fn subscriptions_of(&self, agent: &AgentAddress) -> Vec<(Channel, Subscription)> {
        let channels = self.channels().await;
        let mut out = Vec::new();
        for channel in channels {
            if let Some(sub) = channel.subscription_of(agent).await {
                out.push((channel, sub));
            }
        }
        out
    }

    /// Subscribes an agent to a channel.
    pub async fn subscribe(
        &self,
        subscriber: &AgentAddress,
        channel_id: &ChannelId,
        mode: SubscriptionMode,
    ) -> Result<Subscription> {
        let _membership = self.manifests.read().await;
        self.authorize_channel(subscriber, channel_id, ChannelAction::Subscribe)
            .await?;
        self.authorize_channel(subscriber, channel_id, ChannelAction::Read)
            .await?;
        let channel = self.channel(channel_id).await.ok_or_else(|| {
            ProtocolError::ChannelNotFound(format!(
                "channel `{channel_id}` is not open in room `{}`",
                self.id
            ))
        })?;

        Ok(channel.subscribe(subscriber.clone(), mode).await)
    }

    /// Ingests a replicated channel event from a remote fabric.
    pub async fn ingest_channel_sync(
        &self,
        payload: &crate::acp::intent::ChannelSyncPayload,
    ) -> Result<()> {
        if payload.message.task.is_some() {
            return Err(ProtocolError::PolicyDenied(
                "board tasks are local to the owning fabric".into(),
            ));
        }
        let channel = self.open_channel(payload.channel.clone()).await;
        channel.record_replicated(payload.message.clone()).await;
        Ok(())
    }

    /// Attaches an outbound transport sender to replicate local channel publications to a remote room.
    pub async fn add_channel_replicator(&self, sender: Arc<dyn TransportSender>) {
        self.attach_replicator(sender).await;
    }

    /// Publishes a message to a channel, advancing its monotonic log.
    pub async fn publish(
        &self,
        from: &AgentAddress,
        channel_id: &ChannelId,
        body: impl Into<String>,
        mentions: Vec<AgentAddress>,
    ) -> Result<(ChannelMessage, Vec<AgentAddress>)> {
        self.post(from, channel_id, body.into(), mentions, None)
            .await
    }

    /// Post an explicit, locally claimable task. Tasks have the channel's
    /// retention lifetime and are never replicated to independent fabrics.
    pub async fn publish_task(
        &self,
        from: &AgentAddress,
        channel_id: &ChannelId,
        body: impl Into<String>,
        mentions: Vec<AgentAddress>,
    ) -> Result<(ChannelMessage, Vec<AgentAddress>)> {
        self.authorize_channel(from, channel_id, ChannelAction::Coordinate)
            .await?;
        self.post(
            from,
            channel_id,
            body.into(),
            mentions,
            Some(BoardTask::Open),
        )
        .await
    }

    /// Claims and leave are serialized. A claim cannot survive a concurrent
    /// disconnect. Closed entries stay closed until their log record expires.
    pub async fn update_task(
        &self,
        actor: &AgentAddress,
        channel_id: &ChannelId,
        seq: u64,
        action: TaskAction,
    ) -> Result<BoardTask> {
        let _membership = self.manifests.read().await;
        self.authorize_channel(actor, channel_id, ChannelAction::Read)
            .await?;
        self.authorize_channel(actor, channel_id, ChannelAction::Coordinate)
            .await?;
        let channel = self
            .channel(channel_id)
            .await
            .ok_or_else(|| ProtocolError::ChannelNotFound(channel_id.to_string()))?;
        channel.update_task(actor, seq, action).await
    }

    async fn post(
        &self,
        from: &AgentAddress,
        channel_id: &ChannelId,
        body: String,
        mentions: Vec<AgentAddress>,
        task: Option<BoardTask>,
    ) -> Result<(ChannelMessage, Vec<AgentAddress>)> {
        if body.trim().is_empty()
            || body.len() > MAX_BOARD_MESSAGE_BYTES
            || mentions.len() > MAX_BOARD_MENTIONS
        {
            return Err(ProtocolError::RoomError(format!(
                "expected a nonempty message up to {MAX_BOARD_MESSAGE_BYTES} bytes with at most {MAX_BOARD_MENTIONS} mentions"
            )));
        }
        self.authorize_channel(from, channel_id, ChannelAction::Publish)
            .await?;
        let channel = self.channel(channel_id).await.ok_or_else(|| {
            ProtocolError::ChannelNotFound(format!(
                "channel `{channel_id}` is not open in room `{}`",
                self.id
            ))
        })?;

        for mention in &mentions {
            if mention != from {
                self.authorize_channel(mention, channel_id, ChannelAction::Read)
                    .await?;
            }
        }

        let message = channel.publish(from.clone(), body, mentions, task).await;

        // Replicate to remote fabrics/rooms if replicators are attached.
        let replicators = self.replicators.read().await.clone();
        if message.task.is_none() && !replicators.is_empty() {
            let sync_intent = MessageIntent::channel_sync(channel_id.clone(), message.clone());
            let envelope = AgentEnvelope::new(
                from.clone(),
                AgentAddress::parse(&format!("agent://{}/channel-sync", self.id))
                    .unwrap_or_else(|_| from.clone()),
                sync_intent,
            );
            for rep in replicators {
                let _ = rep.send(envelope.clone()).await;
            }
        }

        let mut notified = Vec::new();
        for sub in channel.subscribers().await {
            if sub.agent == *from {
                continue;
            }
            let Some(reason) = channel
                .notification_for(&sub.agent, &message)
                .await
                .reason()
            else {
                continue;
            };

            let envelope = AgentEnvelope::new(
                from.clone(),
                sub.agent.clone(),
                MessageIntent::channel_notify(
                    channel_id.clone(),
                    message.seq,
                    from.clone(),
                    reason,
                    preview_of(&message.body),
                ),
            );
            if self.dispatch(envelope).await.is_ok() {
                notified.push(sub.agent);
            }
        }

        Ok((message, notified))
    }

    // -----------------------------------------------------------------
    // Point-to-Point Messaging & Delegation
    // -----------------------------------------------------------------

    /// Dispatches an envelope into the fabric routing network.
    pub async fn dispatch(&self, envelope: AgentEnvelope) -> Result<()> {
        self.router.route(envelope).await
    }

    /// Sends a delegation without awaiting the outcome.
    pub async fn delegate(
        &self,
        sender: &AgentAddress,
        target: &AgentAddress,
        task: impl Into<String>,
        budget: Option<DelegationBudget>,
    ) -> Result<uuid::Uuid> {
        let envelope = self
            .build_delegation(sender, target, task.into(), budget)
            .await?;
        let id = envelope.id;
        self.dispatch(envelope).await?;
        Ok(id)
    }

    /// Delegates a task and awaits the peer's terminal outcome.
    pub async fn request(
        &self,
        handle: &MailboxHandle,
        sender: &AgentAddress,
        target: &AgentAddress,
        task: impl Into<String>,
        budget: Option<DelegationBudget>,
        timeout: Duration,
    ) -> Result<DelegationOutcome> {
        let envelope = self
            .build_delegation(sender, target, task.into(), budget)
            .await?;
        handle
            .exchange(envelope, timeout, |env| {
                self.router.dispatch_for(handle, env)
            })
            .await?
            .outcome()
            .ok_or_else(|| ProtocolError::DelegationError("unexpected delegation reply".into()))
    }

    /// Builds and validates a delegation envelope, without dispatching it.
    pub async fn build_delegation(
        &self,
        sender: &AgentAddress,
        target: &AgentAddress,
        task: String,
        budget: Option<DelegationBudget>,
    ) -> Result<AgentEnvelope> {
        if !self.can_delegate(sender, target).await {
            return Err(ProtocolError::Unreachable(format!(
                "target agent `{target}` is not a member of fabric `{}`",
                self.id
            )));
        }

        let budget = budget.unwrap_or_default().descend()?;
        Ok(AgentEnvelope::new(
            sender.clone(),
            target.clone(),
            MessageIntent::delegate(task),
        )
        .with_budget(budget))
    }

    /// Sends a natural language query and awaits the peer's informational reply.
    pub async fn ask(
        &self,
        handle: &MailboxHandle,
        sender: &AgentAddress,
        target: &AgentAddress,
        prompt: impl Into<String>,
        timeout: Duration,
    ) -> Result<String> {
        if self.get_member(target).await.is_none() {
            return Err(ProtocolError::Unreachable(format!(
                "target agent `{target}` is not a member of fabric `{}`",
                self.id
            )));
        }

        let envelope = AgentEnvelope::new(
            sender.clone(),
            target.clone(),
            MessageIntent::query(prompt.into()),
        );
        match handle
            .exchange(envelope, timeout, |env| {
                self.router.dispatch_for(handle, env)
            })
            .await?
            .intent
        {
            MessageIntent::Inform(payload) => Ok(payload.reply),
            MessageIntent::Resolve(payload) => Ok(payload.output),
            MessageIntent::Reject(payload) => Err(ProtocolError::DelegationError(payload.reason)),
            other => Err(ProtocolError::DelegationError(format!(
                "unexpected reply: {}",
                other.summary()
            ))),
        }
    }

    // -----------------------------------------------------------------
    // Gateways and Replicators
    // -----------------------------------------------------------------

    /// Attaches an outbound transport replicator.
    pub async fn attach_replicator(&self, sender: Arc<dyn TransportSender>) {
        let mut guard = self.replicators.write().await;
        guard.push(sender);
    }

    /// Attaches a remote gateway forwarding a prefix to an external transport sender.
    /// Attach a gateway, declaring how it admits an envelope that leaves the
    /// process (`[INV-ACP-02]`, `[INV-SEC-19]`).
    ///
    /// The enforcement value is required. A default would be a policy nobody
    /// chose, which is how the boundary shipped unsigned in the first place.
    pub async fn add_remote_gateway(
        &self,
        prefix: String,
        sender: Arc<dyn TransportSender>,
        enforcement: super::BoundaryEnforcement,
    ) {
        self.router
            .add_remote_gateway(prefix, sender, enforcement)
            .await;
    }

    pub async fn get_member(&self, address: &AgentAddress) -> Option<FabricMember> {
        let guard = self.manifests.read().await;
        let manifest = guard.get(address)?.clone();
        let mailbox = self.router.mailbox_handle(address).await?;
        Some(FabricMember { manifest, mailbox })
    }
}

/// Member handle resolved on the fabric.
pub struct FabricMember {
    pub manifest: AgentManifest,
    pub mailbox: MailboxHandle,
}

fn preview_of(body: &str) -> String {
    const LIMIT: usize = 120;
    if body.chars().count() <= LIMIT {
        return body.to_string();
    }
    let truncated: String = body.chars().take(LIMIT).collect();
    format!("{truncated}…")
}
