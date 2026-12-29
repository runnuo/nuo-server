use super::*;

/// Wall-clock now in Unix-epoch milliseconds, for round-interrupt records
/// (C11). Same convention as the TUI's `now_epoch_ms`. Shared with the
/// driver's crash-residue inference.
pub(crate) fn unix_epoch_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[derive(Clone)]
pub struct HostParams {
    pub identity: AgentIdentity,
    pub preset: AgentDefinition,
}
pub struct HostedThread {
    /// Readers hold this gate for a scheduled run. Purge waits for all
    /// readers after cancellation before deleting the durable thread.
    pub spawn: Option<Arc<SpawnGate>>,
    /// The workspace root, when one is bound (a workspace-free
    /// persona has none).
    pub workspace_root: Option<PathBuf>,
    /// Channel accounting shared with the assembled agent.
    pub human_channel: Arc<nuo_agent::HumanChannel>,
    pub session: Arc<ThreadSession>,
    pub req_tx: mpsc::Sender<AgentRequest>,
    pub events: broadcast::Sender<AgentResponse>,
    pub cancel: CancellationToken,
    /// Released once the driver task has fully unwound (normal exit or
    /// panic-eviction). Purge waits on it before deleting durable state.
    pub driver_done: Arc<tokio::sync::Semaphore>,
    pub shared_confinement: nuo_protocol::SharedConfinement,
    /// The panel-facing tracker folding this session's event stream
    /// Owned here so the broadcast-tap task can fold events in
    /// and the registry can read rows out for snapshots.
    pub tracker: Arc<Mutex<MonitorTracker>>,
    /// Durable workspace trust store for the project at
    /// [`HostedThread::workspace_root`]. Reachable through
    /// [`AttachHandle`] so the WS attach path can push the trust decision to a
    /// client when the workspace contributions are unreviewed
    /// (`WorkspaceTrustState::needs_review`).
    pub security: Arc<crate::security::workspace::WorkspaceSecurityStore>,

    /// Attach-time state-sync buffer: the startup events an attaching client
    /// cannot reconstruct (active provider/model, picker snapshot, key
    /// readiness, harness state). Filled by the broadcast-tap; snapshotted into
    /// each attaching client so it hydrates immediately.
    pub sync_buffer: Arc<Mutex<AttachSyncBuffer>>,
    /// Backend-owned slash-command vocabulary for every attached frontend.
    pub command_catalog: nuo_protocol::CommandCatalog,
    /// Provider/model/tunings the session boots into, resolved during assembly.
    /// Used as the snapshot's fallback when the session has no durable `/models`
    /// pin yet ( hydration).
    pub initial_provider: String,
    pub initial_model: String,
    pub initial_effort: Option<String>,
    pub initial_thinking: Option<bool>,
    /// When this hosted session was created (wall-clock, monotonic). Drives
    /// the idle reaper: a session that stays `is_empty_unpersisted` (no real
    /// content, never written to disk) past the idle TTL is reclaimed so
    /// abandoned empty sessions cannot accumulate in memory. `Instant` is
    /// process-local and never persisted, matching the in-memory-only nature
    /// of the sessions it guards.
    pub created_at: std::time::Instant,
    /// Handle on the session's primary agent (the same `Arc` the bootstrap
    /// hands out as `agent_for_session_end`) so the registry can fire
    /// SessionEnd hooks when the session ends — killed over the
    /// control plane, reaped, or torn down on server shutdown. The driver
    /// task owns the agent otherwise. `None` only for hand-built test
    /// entries, which carry no agent and fire nothing.
    pub agent_for_session_end: Option<Arc<Agent>>,
}

pub type SpawnGate = tokio::sync::RwLock<crate::composition::role_plugins::SessionSpawn>;

/// A claimed session whose local harness is still being assembled.
///
/// `[INV-ATTACH-03]`: this exists so `Wire::Welcome` can be sent
/// before any store load, harness construction, skill discovery, hook, or
/// credential work. The client-facing channels are created here; the build
/// task fills them in.
pub struct PendingSession {
    pub id: String,
    /// Keep the runtime visible to grant reload from registration through promotion.
    pub(super) spawn: std::sync::OnceLock<std::sync::Weak<SpawnGate>>,
    pub workspace_root: Option<PathBuf>,
    /// Canonical staffing role this session was claimed under. The monitor
    /// row carries it so every role-scoped listing can filter without opening
    /// the store.
    pub role: String,
    pub events: broadcast::Sender<AgentResponse>,
    pub req_tx: mpsc::Sender<AgentRequest>,
    /// Current readiness phase. A `watch` channel (not a bare cell) so a
    /// control-plane caller can await the transition without polling.
    pub phase: Arc<tokio::sync::watch::Sender<nuo_protocol::ThreadPhase>>,
    pub cancel: CancellationToken,
    /// Released once the build task has fully unwound. A purge waits on this
    /// before deleting a target so a late promotion cannot resurrect it.
    pub done: Arc<tokio::sync::Semaphore>,
    pub human_channel: Arc<nuo_agent::HumanChannel>,
    pub sync_buffer: Arc<Mutex<AttachSyncBuffer>>,
    /// Weak pointer to the promoted [`HostedThread`], latched when assembly
    /// finishes so connections that subscribed while `Building` read live
    /// snapshots and session identities on lag recovery or re-subscription.
    pub promoted: Arc<std::sync::OnceLock<std::sync::Weak<HostedThread>>>,
    pub started_at: std::time::Instant,
}

pub(super) struct SessionParticipant<'a> {
    pub agent: &'a Arc<Agent>,
    pub workspace: Option<&'a std::path::Path>,
    pub provider: Arc<std::sync::RwLock<Arc<dyn nuo_protocol::Provider>>>,
}

pub(super) struct SessionMailbox {
    pub owner: broadcast::Sender<AgentResponse>,
    pub inbox: SessionInbox,
}

/// A control-only registration keeps its mailbox parked. A bound session can
/// additionally serve peer requests when the operator grants it a link.
pub(super) enum SessionInbox {
    Control { _mailbox: crate::acp::Mailbox },
    Participant(super::peer::HostedPeer),
}

impl PendingSession {
    pub(super) fn cancel_build(&self) {
        self.cancel.cancel();
        self.phase.send_replace(nuo_protocol::ThreadPhase::Failed {
            code: Some(nuo_protocol::ERR_SESSION_GONE.to_string()),
            message: "thread creation cancelled".into(),
        });
        let _ = self.events.send(AgentResponse::Exit);
    }
}

/// What an attach resolved to: a building session or a fully hosted one.
///
/// Both variants expose the same minimal attach surface (identity, event bus,
/// request channel, human-channel, phase), which is all
/// `handle_wire_stream` needs now that hydration happens over the snapshot.
#[derive(Clone)]
pub enum AttachHandle {
    Building(Arc<PendingSession>),
    Hosted(Arc<HostedThread>),
}

impl AttachHandle {
    /// Control and scheduled callers have no wire phase stream. Join the same
    /// claim through promotion, without picking up a replacement driver.
    pub(super) async fn wait_until_ready(self) -> Result<Arc<HostedThread>, String> {
        use nuo_protocol::ThreadPhase;
        let pending = match self {
            Self::Hosted(entry) => return Ok(entry),
            Self::Building(pending) => pending,
        };
        let mut phase = pending.phase.subscribe();
        let outcome = tokio::select! {
            biased;
            _ = pending.cancel.cancelled() => return Err("session assembly cancelled".into()),
            outcome = tokio::time::timeout(BUILD_BUDGET,
                phase.wait_for(|state| !matches!(state, ThreadPhase::Preparing{..}))) => {
                    outcome.map_err(|_| "timed out waiting for session assembly")?
                        .map_err(|_| "session assembly task ended")?.clone()
                }
        };
        if let ThreadPhase::Failed { message, .. } = outcome {
            return Err(message);
        }
        pending
            .promoted
            .get()
            .and_then(std::sync::Weak::upgrade)
            .ok_or_else(|| "session no longer hosted after assembly".to_string())
    }

    pub async fn session_id(&self) -> String {
        match self {
            Self::Building(p) => {
                if let Some(hosted) = p.promoted.get().and_then(std::sync::Weak::upgrade) {
                    hosted.session.id().await
                } else {
                    p.id.clone()
                }
            }
            Self::Hosted(h) => h.session.id().await,
        }
    }

    pub fn events(&self) -> broadcast::Sender<AgentResponse> {
        match self {
            Self::Building(p) => p.events.clone(),
            Self::Hosted(h) => h.events.clone(),
        }
    }

    pub fn req_tx(&self) -> mpsc::Sender<AgentRequest> {
        match self {
            Self::Building(p) => p.req_tx.clone(),
            Self::Hosted(h) => h.req_tx.clone(),
        }
    }

    pub fn human_channel(&self) -> Arc<nuo_agent::HumanChannel> {
        match self {
            Self::Building(p) => p.human_channel.clone(),
            Self::Hosted(h) => h.human_channel.clone(),
        }
    }

    pub fn workspace_root(&self) -> Option<&std::path::Path> {
        match self {
            Self::Building(p) => p.workspace_root.as_deref(),
            Self::Hosted(h) => h.workspace_root.as_deref(),
        }
    }

    /// Join under the same watch lock used to publish the initial snapshot.
    /// A subscriber either receives that broadcast or hydrates live, never both.
    pub(crate) fn subscribe(
        &self,
    ) -> (
        nuo_protocol::ThreadPhase,
        broadcast::Receiver<AgentResponse>,
    ) {
        let (phase, rx, cancel) = match self {
            Self::Building(p) => {
                let phase = p.phase.borrow();
                (phase.clone(), p.events.subscribe(), &p.cancel)
            }
            Self::Hosted(h) => (
                nuo_protocol::ThreadPhase::Ready,
                h.events.subscribe(),
                &h.cancel,
            ),
        };
        if cancel.is_cancelled() {
            return (
                nuo_protocol::ThreadPhase::Failed {
                    code: Some(nuo_protocol::ERR_SESSION_GONE.into()),
                    message: "thread is no longer live".into(),
                },
                rx,
            );
        }
        (phase, rx)
    }

    /// Resolve this attachment only, even if another session reused the same id.
    fn live(&self) -> Option<Arc<HostedThread>> {
        match self {
            Self::Building(p) => p.promoted.get()?.upgrade(),
            Self::Hosted(h) => Some(h.clone()),
        }
    }

    pub(crate) async fn preview_skill(
        &self,
        name: &str,
    ) -> Result<nuo_protocol::SkillPreview, String> {
        let hosted = self
            .live()
            .filter(|h| !h.cancel.is_cancelled())
            .ok_or("Thread is not ready")?;
        let agent = hosted
            .agent_for_session_end
            .as_ref()
            .ok_or("Thread has no agent")?;
        tokio::select! {
            biased;
            _ = hosted.cancel.cancelled() => Err("Thread closed".into()),
            result = agent.preview_skill(name) => result,
        }
    }

    /// The authoritative hydration frame, when it exists yet.
    ///
    /// A hosted session (or a `Building` handle that has already promoted to a
    /// live `HostedThread`) builds the snapshot on demand from live durable
    /// state so lag re-anchoring and re-subscriptions never replay a stale
    /// attach-time snapshot. A `Building` handle whose promoted `HostedThread`
    /// was already evicted returns `None` rather than a frozen historical copy.
    pub async fn snapshot(&self) -> Option<nuo_protocol::ThreadSnapshot> {
        Some(crate::hosting::snapshot::build_full_session_snapshot(self.live()?.as_ref()).await)
    }
}

/// A resolved session binding: an optional workspace plus the staffing role.
#[derive(Clone)]
pub struct SessionBinding {
    pub workspace: Option<nuo_protocol::WorkspaceBinding>,
    pub role: Option<String>,
}

impl SessionBinding {
    pub fn workspace(root: PathBuf) -> Self {
        Self {
            workspace: Some(nuo_protocol::WorkspaceBinding::new(root)),
            role: None,
        }
    }

    pub fn unbound() -> Self {
        Self {
            workspace: None,
            role: None,
        }
    }

    pub fn workspace_root(&self) -> Option<PathBuf> {
        self.workspace.as_ref().map(|binding| binding.root.clone())
    }
}
pub enum ResolveOutcome {
    Welcome(AttachHandle),
    Pick {
        sessions: Vec<ThreadOverview>,
    },
    /// A refusal the client is expected to branch on (
    /// `[INV-ATTACH-01]`).
    ///
    /// The taxonomy travels with the message so the decision site never has to
    /// sniff prose: `code` is `Some(...)` only when the server can prove which
    /// recovery is legitimate. `None` means "no specific taxonomy" and a client
    /// MUST treat it as unrecoverable rather than invent a recovery it cannot
    /// justify.
    Refused {
        message: String,
        code: Option<&'static str>,
    },
}

impl ResolveOutcome {
    /// A refusal with a machine-readable taxonomy.
    pub fn refused(code: &'static str, message: impl Into<String>) -> Self {
        Self::Refused {
            message: message.into(),
            code: Some(code),
        }
    }

    /// A refusal with no specific taxonomy (unrecoverable for the client).
    pub fn refused_untaxed(message: impl Into<String>) -> Self {
        Self::Refused {
            message: message.into(),
            code: None,
        }
    }
}

/// The host-level observability topic: one broadcast channel
/// carrying [`MonitorEvent`] diffs for every hosted session. The registry is
/// the only publisher; any number of monitor clients subscribe. A fresh
/// subscriber is expected to first take a [`ThreadRegistry::monitor_snapshot`]
/// so events published before it subscribed are not lost.
pub type MonitorBus = broadcast::Sender<MonitorEvent>;

/// Server provenance for monitor snapshots: who the host is and when it
/// started. A `/serve` prehost (no host record) reports `started_at: 0`.
#[derive(Clone, Default)]
pub struct MonitorMeta {
    pub project_root: Option<String>,
    pub started_at: u64,
}

#[derive(Clone)]
pub struct ThreadRegistry {
    pub(crate) media: crate::media::Service,
    pub(crate) storage: crate::storage::ServerStorage,
    pub(super) params: Option<HostParams>,
    pub(super) sessions: Arc<Mutex<HashMap<String, Arc<HostedThread>>>>,
    /// Sessions whose identity is claimed but whose harness is still being
    /// assembled. Kept separate from `sessions` so every existing
    /// lifecycle/monitor path keeps operating on fully hosted entries only;
    /// `session_count`/`has_active_work` include this map so a building
    /// session is never mistaken for an idle server.
    pub(super) building: Arc<Mutex<HashMap<String, Arc<PendingSession>>>>,
    pub(super) monitor: MonitorBus,
    pub(super) lifecycle: Arc<crate::daemon::shutdown::ServerLifecycle>,
    pub(super) meta: Arc<Mutex<MonitorMeta>>,
    /// Server-level task fabric (D6): rehosted services and other
    /// owner-less tasks live here, published onto the monitor bus as
    /// `TaskUpdated`/`TaskRemoved` diffs and folded into monitor snapshots.
    pub(super) server_tasks: Arc<crate::jobs::BackgroundJobManager>,
    /// The live server-task rows folded for snapshots (id → row).
    pub(super) server_task_rows:
        Arc<std::sync::Mutex<HashMap<String, nuo_protocol::MonitoredTask>>>,
    /// Latest durability-health state (D4): folded from the
    /// persistence supervisor's transitions for monitor snapshots and
    /// published as `PersistenceHealth` diffs. `None` = never degraded.
    pub(super) persistence_health:
        Arc<std::sync::Mutex<Option<nuo_protocol::monitor::PersistenceHealth>>>,
    /// Server-level latest picker snapshot (cross-session model ordering).
    /// The picker's recency data lives in the shared SQLite `ConnectionUsage`,
    /// so a snapshot built by any one session's driver is global truth — but
    /// the driver only pushes it onto its *own* bus. This cache (shared by
    /// every `BoundSession.server_picker`) lets a freshly attached client of
    /// any session hydrate the current global ordering instead of the stale
    /// one captured at that session's last local switch.
    pub(super) latest_picker: Arc<Mutex<Option<AgentResponse>>>,
    /// Authoritative runtime configuration shared across all hosted sessions.
    pub(super) shared_config: crate::SharedConfig,
    /// Authoritative model recency telemetry shared across all hosted sessions.
    pub(super) shared_provider_usage: Arc<std::sync::OnceLock<crate::SharedProviderState>>,
    /// Process-wide multiplexed filesystem watcher shared across all hosted
    /// sessions ( `[INV-WATCH-01]`). Lazily initialized on the first
    /// session assembly so startup never blocks on OS watcher setup.
    pub(super) shared_fs_watcher: Arc<std::sync::Mutex<Option<nuo_host::FsWatcher>>>,
    /// The server's Archivist conversational service: lazily
    /// consulted by the `AskArchivist` control verb; one agent, borrowed
    /// provider per round.
    pub(super) archivist: Arc<crate::memory::service::ArchivistService>,
    /// The server's agent communication fabric (ACP). The Hypervisor
    /// and every hosted session register their agent endpoints here.
    pub(super) fabric: crate::acp::Fabric,
    /// The session mailboxes' parked handles so teardown can drop them
    /// deterministically.
    pub(super) session_mailboxes: Arc<Mutex<HashMap<String, SessionMailbox>>>,
    /// The Hypervisor station, constructed lazily on the first
    /// hosted-session assemble.
    pub(super) hypervisor: Arc<Mutex<Option<Arc<crate::hosting::hypervisor::Hypervisor>>>>,
    /// Serializes durable purge against new session claims. A purge holds the
    /// write side for its whole run, so no attach can lazy-resume a thread
    /// between the `is_hosted` probe and the row delete.
    pub(super) purge_gate: Arc<tokio::sync::RwLock<()>>,
}

/// How long a never-persisted (empty) hosted session may sit idle before the
/// reaper reclaims it. Five minutes is comfortably longer than any legitimate
/// create→attach→first-prompt gap, so an empty session a user is about to
/// type into is never swept from under them.
pub(super) const IDLE_EMPTY_SESSION_TTL: std::time::Duration =
    std::time::Duration::from_secs(5 * 60);

/// How often the idle-empty reaper sweeps. One minute keeps abandoned empty
/// sessions bounded without meaningfully waking the server.
pub(super) const IDLE_REAPER_INTERVAL: std::time::Duration = std::time::Duration::from_secs(60);

/// Per-session budget for `SessionEnd` hooks during teardown.
/// A user hook runs an external process; a hung one must not pin the server
/// (this bound applies to single-session kills; server shutdown sizes the
/// same budget against its remaining grace).
pub(super) const DEFAULT_SESSION_END_HOOK_BUDGET: std::time::Duration =
    std::time::Duration::from_secs(5);
/// A purge waits for a cancelled driver to finish unwinding before deleting
/// its durable rows. A driver that cannot settle in this budget is skipped,
/// never deleted underneath.
pub(super) const DRIVER_SHUTDOWN_BUDGET: std::time::Duration = std::time::Duration::from_secs(15);

/// Total budget for assembling a claimed session. Hooks, local skill scans and
/// store loads all have their own bounds; this is the backstop that turns a
/// wedged build into a visible `SessionPhase::Failed` instead of a session that
/// stays `Preparing` forever.
pub(super) const BUILD_BUDGET: std::time::Duration = std::time::Duration::from_secs(120);

/// Defensive pre-`Ready` request buffer. The client queues until the snapshot
/// arrives; this bounds what a misbehaving client can enqueue on the server.
pub(super) const SESSION_REQUEST_BUFFER: usize = 256;
/// How long an idle *persisted* hosted session with no attached clients may
/// stay resident before it is suspended (torn down in memory; the transcript
/// is durable, so the next attach lazy-resumes it). This is what bounds the
/// server's memory: without it, every real session a server ever hosted
/// stayed resident forever (full transcript + agent + MCP runtime + tasks).
pub(super) const IDLE_HOSTED_SESSION_TTL: std::time::Duration =
    std::time::Duration::from_secs(30 * 60);

impl ThreadRegistry {
    /// Construct a server registry in `ServerPhase::Initializing { stage: Storage }`
    /// without blocking disk or SQLite I/O so listeners can bind immediately
    /// ( `[INV-SRVPHASE-01]`, `[INV-SRVPHASE-02]`).
    pub fn new_initializing(params: HostParams) -> Self {
        Self::with_meta(
            Some(params),
            crate::daemon::shutdown::ServerLifecycle::new_initializing(
                nuo_protocol::ServerInitStage::Storage,
            ),
            None,
        )
    }

    pub fn prehost_only(database: nuo_persistence::db::PersistenceHandle) -> Self {
        Self::with_meta(
            None,
            crate::daemon::shutdown::ServerLifecycle::new_ready(),
            Some(database),
        )
    }

    fn with_meta(
        params: Option<HostParams>,
        lifecycle: crate::daemon::shutdown::ServerLifecycle,
        database: Option<nuo_persistence::db::PersistenceHandle>,
    ) -> Self {
        let (monitor, _) = broadcast::channel::<MonitorEvent>(256);
        // Construction-order scaffold: the Archivist service joins the mesh
        // tracker at build time (its mailbox + delegation tool both bind to
        // the one tracker), so the tracker is built first and handed over.
        let storage = database
            .map(crate::storage::ServerStorage::ready)
            .unwrap_or_default();
        let initial_config = if storage.database().is_ok() {
            nuo_persistence::config::Config::load()
        } else {
            Default::default()
        };
        let policy = super::peer::policy(&initial_config.collaboration);
        let fabric = crate::acp::Fabric::with_policy("nuo-local", Arc::new(policy));
        let archivist = Arc::new(crate::memory::service::ArchivistService::with_fabric(
            fabric.clone(),
            storage.clone(),
        ));
        Self {
            media: crate::media::Service::default(),
            params,
            sessions: Arc::new(Mutex::new(HashMap::new())),
            building: Arc::new(Mutex::new(HashMap::new())),
            monitor,
            lifecycle: Arc::new(lifecycle),
            meta: Arc::new(Mutex::new(MonitorMeta::default())),
            server_tasks: Arc::new(crate::jobs::BackgroundJobManager::with_storage(
                storage.clone(),
            )),
            storage,
            server_task_rows: Arc::new(std::sync::Mutex::new(HashMap::new())),
            persistence_health: Arc::new(std::sync::Mutex::new(None)),
            latest_picker: Arc::new(Mutex::new(None)),
            shared_config: Arc::new(tokio::sync::RwLock::new(initial_config)),
            shared_provider_usage: Default::default(),
            shared_fs_watcher: Arc::new(std::sync::Mutex::new(None)),
            fabric,
            archivist,
            session_mailboxes: Arc::new(Mutex::new(HashMap::new())),
            hypervisor: Arc::new(Mutex::new(None)),
            purge_gate: Arc::new(tokio::sync::RwLock::new(())),
        }
    }

    /// Return the server-wide multiplexed [`nuo_host::FsWatcher`], lazily
    /// initializing it on first use ( `[INV-WATCH-01]`).
    pub fn shared_fs_watcher(&self) -> Option<nuo_host::FsWatcher> {
        let mut slot = self
            .shared_fs_watcher
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(ref watcher) = *slot {
            return Some(watcher.clone());
        }
        match nuo_host::FsWatcher::new(nuo_host::FsWatcher::DEFAULT_DEBOUNCE) {
            Ok(watcher) => {
                *slot = Some(watcher.clone());
                Some(watcher)
            }
            Err(error) => {
                tracing::warn!(%error, "could not initialize server-wide filesystem watcher");
                None
            }
        }
    }

    /// Unique server boot identifier from [`crate::daemon::shutdown::ServerLifecycle`].
    pub fn server_id(&self) -> &str {
        self.lifecycle.server_id()
    }

    /// Current global [`nuo_protocol::ServerPhase`] from [`crate::daemon::shutdown::ServerLifecycle`].
    pub fn server_phase(&self) -> nuo_protocol::ServerPhase {
        self.lifecycle.phase()
    }

    /// Watch receiver for reliable, lag-free [`nuo_protocol::ServerPhase`] transitions.
    pub fn subscribe_server_phase(
        &self,
    ) -> tokio::sync::watch::Receiver<nuo_protocol::ServerPhase> {
        self.lifecycle.subscribe()
    }

    /// Transition the server's global phase on the single `ServerLifecycle`
    /// watch channel ( `[INV-SRVPHASE-01]` `[INV-SRVPHASE-07]`).
    ///
    /// Phase transitions stream exclusively from `watch` — never duplicated
    /// onto the lossy `MonitorBus` broadcast channel.
    pub fn set_server_phase(&self, phase: nuo_protocol::ServerPhase) {
        self.lifecycle.set_phase(phase);
    }

    /// Latest cached durability-health state (if degraded or observed).
    #[allow(clippy::unwrap_used)]
    pub fn persistence_health_snapshot(&self) -> Option<nuo_protocol::PersistenceHealth> {
        self.persistence_health.lock().unwrap().clone()
    }

    /// Server startup timestamp (Unix seconds).
    pub async fn server_started_at(&self) -> u64 {
        self.meta.lock().await.started_at
    }

    pub(crate) fn schedule_config(&self) -> crate::SharedConfig {
        self.shared_config.clone()
    }

    pub(crate) async fn install_config(&self, config: nuo_persistence::config::Config) {
        let (spawn_changed, workflows_changed) = {
            let mut current = self.shared_config.write().await;
            let spawn_changed = (config.collaboration.spawn != current.collaboration.spawn
                || config.collaboration.delegated_tools != current.collaboration.delegated_tools)
                .then(|| config.collaboration.spawn.clone());
            let workflows_changed = (config.collaboration.workflows
                != current.collaboration.workflows)
                .then(|| config.collaboration.workflows.clone());
            if config.collaboration != current.collaboration {
                // Keep registration and policy reload in the same lock order.
                let mut mailboxes = self.session_mailboxes.lock().await;
                let policy = Arc::new(super::peer::policy(&config.collaboration));
                let activated_at = jiff::Timestamp::now();
                self.fabric.set_routing_policy(policy.clone()).await;
                for entry in mailboxes.values_mut() {
                    if let SessionInbox::Participant(peer) = &mut entry.inbox {
                        peer.apply(&policy, &self.fabric, activated_at);
                    }
                }
            }
            *current = config;
            (spawn_changed, workflows_changed)
        };
        if let Some(grants) = spawn_changed {
            self.sync_live_spawn_grants(grants).await;
        }
        if let Some(workflows) = workflows_changed {
            self.sync_live_workflow_grants(workflows).await;
        }
    }
}

pub(crate) enum AssembleErr {
    NoHost,
    AssembleFailed(Box<dyn std::error::Error>),
}

impl std::fmt::Debug for AssembleErr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoHost => f.write_str("no host parameters"),
            Self::AssembleFailed(e) => write!(f, "assemble failed: {e}"),
        }
    }
}

impl From<String> for AssembleErr {
    fn from(message: String) -> Self {
        Self::AssembleFailed(Box::new(std::io::Error::other(message)))
    }
}
