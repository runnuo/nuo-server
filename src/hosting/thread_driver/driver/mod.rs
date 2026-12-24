//! The live session driver and its request loop.

use super::followup::FollowUpQueue;
use super::recovery::{
    needs_activity_reconcile, recover_crashed_round, request_may_mutate_context,
    request_starts_a_round, ship_queued_follow_ups,
};
use super::*;

mod provider_requests;
mod workspace_trust;

pub struct ThreadDriver {
    pub(crate) ctx: SessionContext,
}

/// The long-lived inputs of one live session.
///
/// `ThreadDriver` is the public handle; this is the state it owns. The loop
/// splits it into `DriverCtx`, which adds per-run bookkeeping.
pub(crate) struct SessionContext {
    /// Inbound requests consumed by this driver.
    pub(crate) req_rx: mpsc::Receiver<AgentRequest>,
    /// Responses bound for the frontend (`resp_tx` in the old code).
    pub(crate) tx: mpsc::UnboundedSender<AgentResponse>,
    /// Inbound request sender, cloned so `/repeat` can self-fire a `Chat`
    /// (`req_tx_for_commands` in the old code).
    pub(crate) req_tx: mpsc::Sender<AgentRequest>,
    /// The primary agent.
    pub(crate) agent: Arc<Agent>,
    /// The primary session store.
    pub(crate) session: Arc<ThreadSession>,
    /// Authoritative runtime configuration shared across all hosted sessions.
    pub(crate) config: crate::SharedConfig,
    /// Authoritative connection usage shared across all hosted sessions.
    pub(crate) provider_usage: crate::SharedProviderState,
    /// The shared provider holder backing the `ProxyProvider`
    /// (`provider_for_task` in the old code).
    pub(crate) provider_holder: Arc<RwLock<Arc<dyn Provider>>>,
    /// Shared skills registry.
    pub(crate) skills_registry: Arc<SkillRegistry>,
    /// Full-duplex subagent registry: maps the parent tool-call
    /// id to the live child handle so a permission / ask_user reply can be
    /// routed back down into the specific subagent that surfaced it.
    pub(crate) subagent_registry: Arc<SubagentRegistry>,
    /// Live MCP runtime: the connected server set, their tools, and status.
    /// Mutated by the `/mcp` modal (toggle / reconnect) and the periodic
    /// catalog refresh; read for the session-context snapshot's MCP pane.
    pub(crate) mcp_runtime: Arc<McpRuntime>,
    /// Workspace execution authority and content-bound extension trust.
    pub(crate) workspace_security: Arc<WorkspaceSecurityStore>,
    /// Live additional-roots handle: trust decisions recompute the admitted
    /// set through it, effective on the next confined tool call.
    pub(crate) shared_additional_roots: nuo_protocol::SharedAdditionalRoots,
    /// Live handle for toggling session-level workspace confinement.
    pub(crate) shared_confinement: nuo_protocol::SharedConfinement,
    /// Backend-owned command vocabulary used by both attach metadata and the
    /// composer completion engine.
    pub(crate) command_catalog: nuo_protocol::CommandCatalog,
    /// Primary round lifecycle: at most one active round, superseded by the
    /// next begin (replaces the old token-slot + generation-counter pair).
    pub(crate) lifecycle: Arc<RoundLifecycle>,
    /// Workspace root of the session.
    pub(crate) project_root: Option<PathBuf>,
    /// Startup mode of the session.
    pub(crate) startup: ThreadStart,
    /// Whether the sessions picker should open on launch (`nuo attach`
    /// with no id).
    pub(crate) open_picker_on_start: bool,
    /// Frontend clipboard bridge ( step 3). The TUI provides a real
    /// impl; a future browser frontend provides its own. Used only by the
    /// `/export` slash command.
    /// Shared token-source ledger (reported vs. estimated token accounting).
    /// Installed into `agent` once at startup; the TUI reads it for the
    /// token-source report modal.
    pub(crate) token_ledger: Arc<nuo_protocol::TokenSourceLedger>,
    /// Application-registered slash command handlers (the extension point for
    /// commands that run Rust logic, e.g. a sibling binary's custom command).
    /// The dispatcher consults this in its unknown-built-in arm, before the
    /// unknown-command error. Empty for `nuo` today; populated by embeddings
    /// that need it.
    pub(crate) extra_commands: Arc<crate::handlers::slash_handler::SlashCommandRegistry>,
    /// Shared hot-reloadable resolved plugin configuration. The mounted tool
    /// plugins hold the same handle; `UpdatePluginConfig` replaces one
    /// plugin's versioned snapshot so changes take effect on the next call
    /// without rebuilding the toolset.
    pub(crate) plugin_config: nuo_protocol::SharedPluginConfig,
    /// Background job manager for asynchronous processes and sub-subagents.
    pub(crate) background_jobs: crate::jobs::BackgroundJobManager,
    /// RAII cancellation guard for all session-scoped background tasks
    /// (skills watcher, MCP config watcher, MCP periodic refresh).
    pub(crate) _teardown_guard: tokio_util::sync::DropGuard,
}

/// Who asked for a trust decision: the difference is a parameter, not an inference.
///
/// A **review** answers "of these candidates, which may load?" — granting a subset is a
/// complete answer, so the unticked candidates become refusals. A **manager** edits one
/// row; the rows it did not touch were never candidates in front of the operator, and
/// refusing them here would delete decisions nobody opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TrustMode {
    Review,
    Scoped,
}

impl ThreadDriver {
    pub(crate) fn new(ctx: SessionContext) -> Self {
        Self { ctx }
    }
}

/// Result of one background OAuth task (authorize or connect).
enum OAuthResult {
    Authorize {
        auth: nuo_protocol::ConnectionAuth,
        provider: String,
        tokens: Option<nuo_model_routing::TokenSet>,
    },
    Connect {
        provider_id: String,
        success: bool,
    },
}

/// Result of one background catalog-sync task.
struct CatalogSyncTaskResult {
    outcome: nuo_model_routing::routing::RoutingSyncOutcome,
    session_id: Option<String>,
}

/// One item yielded by the driver's request/background select loop.
enum Incoming {
    Request(AgentRequest),
    Wake(String),
}

/// Long-lived state owned by one live session's request loop.
///
/// `ThreadDriver` is still the public handle; this is the internal shape the
/// loop works with after the driver has been destructured. It also carries the
/// loop-local bookkeeping that used to live directly in `run` (background
/// task handles, OAuth handoff state, the follow-up queue, and its wake
/// channel).
struct DriverCtx {
    req_rx: mpsc::Receiver<AgentRequest>,
    resp_tx: mpsc::UnboundedSender<AgentResponse>,
    req_tx_for_commands: mpsc::Sender<AgentRequest>,
    agent: Arc<Agent>,
    session: Arc<ThreadSession>,
    shared_config: crate::SharedConfig,
    shared_provider_usage: crate::SharedProviderState,
    provider_for_task: Arc<RwLock<Arc<dyn Provider>>>,
    skills_registry: Arc<SkillRegistry>,
    subagent_registry: Arc<SubagentRegistry>,
    mcp_runtime: Arc<McpRuntime>,
    workspace_security: Arc<WorkspaceSecurityStore>,
    shared_additional_roots: nuo_protocol::SharedAdditionalRoots,
    shared_confinement: nuo_protocol::SharedConfinement,
    completion_engine: crate::hosting::input_completion::InputCompletionEngine,
    lifecycle: Arc<RoundLifecycle>,
    project_root_for_side: Option<PathBuf>,
    startup: ThreadStart,
    open_picker_on_start: bool,
    token_ledger: Arc<nuo_protocol::TokenSourceLedger>,
    extra_commands: Arc<crate::handlers::slash_handler::SlashCommandRegistry>,
    plugin_config: nuo_protocol::SharedPluginConfig,
    background_jobs: crate::jobs::BackgroundJobManager,
    /// Streaming sink handed to a catalog sync spawned by
    /// `RefreshProviderModels`; it lives for the driver's lifetime.
    catalog_sync_tx: mpsc::UnboundedSender<nuo_model_routing::routing::ConnectionUpdate>,
    catalog_sync_rx: mpsc::UnboundedReceiver<nuo_model_routing::routing::ConnectionUpdate>,
    /// OAuth tokens produced by a background authorization, consumed by the
    /// next `AddConnection`.
    pending_oauth_authorization:
        Option<crate::handlers::handlers_provider::PendingOAuthAuthorization>,
    /// The driver owns the follow-up queue authority (M4): boundary watchers
    /// wake the loop here, and the ship pass dequeues the next shippable item.
    followup_wake_tx: mpsc::Sender<String>,
    followup_wake_rx: mpsc::Receiver<String>,
    followup_queue: FollowUpQueue,
    active_oauth_task: Option<tokio::task::JoinHandle<OAuthResult>>,
    active_catalog_sync_task: Option<tokio::task::JoinHandle<CatalogSyncTaskResult>>,
    titler: SessionTitler,
    bg_job_rx: tokio::sync::broadcast::Receiver<crate::jobs::BackgroundJobEvent>,
    /// Keeps session-scoped background tasks alive while the driver runs and
    /// cancels them deterministically on drop ( `[INV-WATCH-03]`).
    _teardown_guard: tokio_util::sync::DropGuard,
}

impl DriverCtx {
    /// Destructure the public driver into the loop context. The completion
    /// engine is built here, as the old inline task did, from the command
    /// catalog and workspace root.
    fn from_driver(driver: ThreadDriver) -> Self {
        let SessionContext {
            req_rx,
            tx: resp_tx,
            req_tx: req_tx_for_commands,
            agent,
            session,
            config: shared_config,
            provider_usage: shared_provider_usage,
            provider_holder: provider_for_task,
            skills_registry,
            subagent_registry,
            mcp_runtime,
            workspace_security,
            shared_additional_roots,
            shared_confinement,
            command_catalog,
            lifecycle,
            project_root: project_root_for_side,
            startup,
            open_picker_on_start,
            token_ledger,
            extra_commands,
            plugin_config,
            background_jobs,
            _teardown_guard,
        } = driver.ctx;
        let completion_engine = crate::hosting::input_completion::InputCompletionEngine::new(
            command_catalog,
            project_root_for_side.clone().unwrap_or_default(),
        )
        .with_skills((*skills_registry).clone());
        // The sync streams one update per connection as it completes.
        // This sender stays alive for the driver's lifetime, so `recv()` yields
        // updates without ever observing a closed channel.
        let (catalog_sync_tx, catalog_sync_rx) =
            mpsc::unbounded_channel::<nuo_model_routing::routing::ConnectionUpdate>();
        let (followup_wake_tx, followup_wake_rx) = mpsc::channel::<String>(16);
        let bg_job_rx = background_jobs.subscribe();
        Self {
            req_rx,
            resp_tx,
            req_tx_for_commands,
            agent,
            session,
            shared_config,
            shared_provider_usage,
            provider_for_task,
            skills_registry,
            subagent_registry,
            mcp_runtime,
            workspace_security,
            shared_additional_roots,
            shared_confinement,
            completion_engine,
            lifecycle,
            project_root_for_side,
            startup,
            open_picker_on_start,
            token_ledger,
            extra_commands,
            plugin_config,
            background_jobs,
            catalog_sync_tx,
            catalog_sync_rx,
            pending_oauth_authorization: None,
            followup_wake_tx,
            followup_wake_rx,
            followup_queue: FollowUpQueue::new(),
            active_oauth_task: None,
            active_catalog_sync_task: None,
            titler: SessionTitler::new(),
            bg_job_rx,
            _teardown_guard,
        }
    }

    /// One-time startup work: token-ledger restore, crash-residue recovery,
    /// initial harness/context emissions, and the provider-picker handshake.
    async fn initialize(&mut self) {
        let agent = Arc::clone(&self.agent);
        let session = Arc::clone(&self.session);
        let resp_tx = self.resp_tx.clone();
        let shared_config = Arc::clone(&self.shared_config);
        let shared_provider_usage = Arc::clone(&self.shared_provider_usage);
        let token_ledger = Arc::clone(&self.token_ledger);
        // Hand the shared token-source ledger to the agent so each turn's token
        // usage (reported vs. estimated) is booked into it for the report modal.
        agent.install_token_ledger(token_ledger.clone());
        let initial_session_id = session.id().await;
        token_ledger.restore_session(&initial_session_id, session.request_usage_records().await);
        token_ledger.restore_round_summaries(&initial_session_id, session.round_summaries().await);
        token_ledger.set_active_session(initial_session_id.clone());
        // Crash-residue recovery. The round path arms the durable
        // `/retry` resume point only on stops it can observe — a terminal
        // error after the provider retry budget, an interrupt past the
        // phase-1 unsend window. A process that dies with a round on the
        // wire (SIGKILL, panic, power loss) runs none of those paths, so
        // the point is never armed and a resumed session answers `/retry`
        // with "Nothing to retry" even though its last round visibly died
        // mid-flight.
        //
        // The reliable residue marker is a request-usage record that is
        // still `InFlight` in the *session store*. Every live settlement
        // path writes a terminal status back before the round ends, and
        // `TokenSourceLedger::restore_session` (called just above) flips
        // the copies it loads to `Abandoned` — but only in the ledger's
        // in-memory map, never in the store. So the store's own `InFlight`
        // means "nobody ever settled this request", and reading it here —
        // before any new round can rewrite the ledger — is exactly the
        // crash signal. (The old comment claimed `restore_session` had
        // already flipped the store copy; it had not, which is why the
        // previous `Abandoned` filter never fired on the first reload and
        // could only ever fire on stale records from an *earlier* round
        // after a resume-then-crash-again sequence — the opposite of the
        // intent.)
        {
            let residue = recover_crashed_round(
                &session,
                session.request_usage_records().await,
                crate::hosting::registry::unix_epoch_ms(),
            )
            .await;
            for record in residue.interrupts {
                if let Err(error) = session.record_round_interrupt(record).await {
                    tracing::warn!(?error, "could not record crash-residue interrupt");
                }
            }
            if let Some(point) = residue.retry_point {
                tracing::info!(
                    session = %initial_session_id,
                    round = point.round,
                    "armed crash-resume /retry point for the terminated round"
                );
                if let Err(error) = session.arm_retry_pending(point).await {
                    tracing::warn!(%error, "could not arm crash-resume retry point");
                }
            }
            // D4: the residue read above is the store's last word on
            // the crash. Commit the reclassification so every reader — not just
            // this process's ledger — sees the abandoned attempt resolved,
            // rather than having it filtered out as an unresolved in-flight.
            match session.settle_abandoned_attempts().await {
                Ok(0) => {}
                Ok(settled) => tracing::info!(
                    session = %initial_session_id,
                    settled,
                    "durably settled abandoned request attempts"
                ),
                Err(error) => {
                    tracing::warn!(%error, "could not settle abandoned request attempts");
                }
            }
        }
        let initial_context = agent
            .estimate_next_request_tokens(&session.model_window().await)
            .total_tokens;
        let _ = resp_tx.send(round_response(
            &initial_session_id,
            nuo_protocol::RoundEvent::ContextTokens(nuo_protocol::ContextTokenSnapshot::new(
                initial_context,
                nuo_protocol::ContextTokenSource::Projection,
            )),
        ));
        // Session-scoped idle snapshot: publishes the `/retry`
        // affordance from the durable resume point so a session whose round
        // stopped before a detach/reattach offers `/retry` from frame one.
        send_harness_state_for_session(
            &resp_tx,
            &initial_session_id,
            &agent,
            &session,
            LoopStatus::Idle,
        )
        .await;
        {
            let mut config = shared_config.write().await;
            let mut provider_usage = shared_provider_usage.write().await;
            let _ = resp_tx.send(AgentResponse::ProviderKeys(provider_key_status(&config)));
            // Record that the default provider + model were activated on startup, so
            // the picker's recency ordering reflects "last used = now" for both
            // stages, and the provider is pinned to the exact model it booted under.
            // Both signals are needed: `record` drives stage-1 provider ordering and
            // `record_model` drives stage-2 model ordering *and* writes the
            // `last_models` pin that `active_model_id_for_entry` consults on the next
            // launch to re-open the provider on its exact model instead of a
            // re-derived default. Recording only the provider (the previous behavior)
            // left `last_models` stale, so a session that booted into a provider —
            // never manually switched its model — reopened on the default-channel
            // model rather than the one it actually ran with. Best-effort: usage
            // tracking is rebuildable state and must never block startup.
            {
                let initial_id =
                    nuo_model_routing::routing::default_provider_id(&config).to_string();
                // Resolve the model the way `build_provider_for` did when main.rs
                // constructed the startup provider: `config.default_model` when the
                // entry serves it, otherwise the entry's default-channel model. The
                // config-only resolver (`resolved_model_name`, *not* the `_with_usage`
                // variant) mirrors that precedence exactly — it ignores `last_models`,
                // so it never pins a model the live provider was not actually built
                // with. Pinning the exact live model (rather than a usage-derived one)
                // is what lets the next launch re-open this provider on the same model.
                let initial_model =
                    nuo_model_routing::routing::resolved_model_name(&config, &initial_id);
                if let Err(error) =
                    provider_usage.record_activation(&initial_id, initial_model.as_deref())
                {
                    tracing::warn!(?error, "could not persist provider/model usage telemetry");
                }
            }
            provider_usage.prune(&mut config);
            // Push the initial model-picker snapshot (default id + per-model
            // favorite / key-ready / last-used) so the picker is ready the moment
            // the user opens it.
            let _ = resp_tx.send(AgentResponse::ProviderPicker(
                crate::handlers::handlers_provider::build_live_picker_state(
                    &config,
                    &provider_usage,
                ),
            ));
            // Attach this thread to the route it boots on and publish the
            // authoritative pair. This is the *same* activation path a session
            // switch takes, so there is exactly one attach rule: a
            // thread that has ever been hosted owns its route from then on, and
            // a preference later changed in another thread cannot silently move
            // it on the next switch.
            //
            // Announcing it also lets an attach client (which subscribes to the
            // broadcast only after the handshake and so misses the startup
            // emissions) seed its hint bar — model name, reasoning effort,
            // `@instance`, context meter — from the same single source the
            // in-process TUI reads, and lets the registry's attach-sync buffer
            // capture and replay it.
            crate::handlers::handlers_provider::reapply_session_selection(
                &config,
                &agent,
                &self.provider_for_task,
                &session,
                &resp_tx,
                &mut provider_usage,
            )
            .await;
        }
        if self.open_picker_on_start {
            let _ = resp_tx.send(AgentResponse::ThreadsOverview(
                build_sessions_overview(&session).await,
            ));
        }
    }

    /// Run the session to completion, exiting when the request channel closes.
    async fn run(mut self) {
        self.initialize().await;
        loop {
            let Some(incoming) = self.next_incoming().await else {
                break;
            };
            match incoming {
                Incoming::Request(req) => self.handle_request(req).await,
                Incoming::Wake(wake_target) => self.handle_followup_wake(wake_target).await,
            }
        }
        self.shutdown();
    }

    /// Wait for the next request or follow-up wake, servicing background
    /// catalog-sync and OAuth completions inline while waiting.
    async fn next_incoming(&mut self) -> Option<Incoming> {
        loop {
            let incoming = tokio::select! {
                res_opt = self.req_rx.recv() => {
                    Incoming::Request(res_opt?)
                }
                wake_res = self.followup_wake_rx.recv() => {
                    match wake_res {
                        Some(target) => Incoming::Wake(target),
                        None => return None,
                    }
                }
                catalog_sync_res = async {
                    if let Some(ref mut task) = self.active_catalog_sync_task {
                        task.await
                    } else {
                        std::future::pending().await
                    }
                } => {
                    self.active_catalog_sync_task = None;
                    if let Ok(res) = catalog_sync_res {
                        let mut config = self.shared_config.write().await;
                        let mut provider_usage = self.shared_provider_usage.write().await;
                        crate::handlers::handlers_provider::apply_catalog_sync_outcome(
                            &mut config,
                            &self.resp_tx,
                            &mut provider_usage,
                            res.outcome,
                            res.session_id,
                        );
                    }
                    continue;
                }
                update = self.catalog_sync_rx.recv() => {
                    if let Some(update) = update {
                        let mut config = self.shared_config.write().await;
                        let mut provider_usage = self.shared_provider_usage.write().await;
                        crate::handlers::handlers_provider::apply_connection_update(
                            &mut config,
                            &self.resp_tx,
                            &mut provider_usage,
                            update,
                        );
                    }
                    continue;
                }
                oauth_res = async {
                    if let Some(ref mut task) = self.active_oauth_task {
                        task.await
                    } else {
                        std::future::pending().await
                    }
                } => {
                    self.active_oauth_task = None;
                    if let Ok(res) = oauth_res {
                        match res {
                            OAuthResult::Authorize { auth, provider, tokens } => {
                                self.pending_oauth_authorization = tokens.map(|tokens| {
                                    crate::handlers::handlers_provider::PendingOAuthAuthorization {
                                        auth,
                                        tokens,
                                    }
                                });
                                if self.pending_oauth_authorization.is_some() {
                                    let _ = self.resp_tx.send(AgentResponse::ConnectStatus(
                                        nuo_protocol::ConnectStatus::Done { provider },
                                    ));
                                }
                            }
                            OAuthResult::Connect { provider_id, success } => {
                                if success {
                                    let mut config = self.shared_config.write().await;
                                    let mut provider_usage = self.shared_provider_usage.write().await;
                                    crate::handlers::handlers_provider::connect_post_oauth(
                                        &mut config,
                                        &self.agent,
                                        &self.provider_for_task,
                                        &self.resp_tx,
                                        &mut provider_usage,
                                        provider_id,
                                    )
                                    .await;
                                }
                            }
                        }
                    }
                    continue;
                }
                bg_evt = self.bg_job_rx.recv() => {
                    match bg_evt {
                        Ok(crate::jobs::BackgroundJobEvent::Completed(outcome))
                            if matches!(outcome.spec, nuo_protocol::JobSpec::Subagent { .. }) =>
                        {
                            self.deliver_completed_subagents().await;
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                            self.deliver_completed_subagents().await;
                        }
                        _ => {}
                    }
                    continue;
                }
            };
            return Some(incoming);
        }
    }

    /// A round-boundary wake (M4): a target round ended. A round the operator
    /// interrupted parks its queue — the user said stop; auto-firing more
    /// prompts after an Esc is never the intent. Ctrl+P / a fresh send re-arms
    /// it.
    ///
    /// The ship pass itself is NOT here: it is evaluated once per loop
    /// iteration below (see `ship_queued_follow_ups`). A wake is a *hint* that
    /// a boundary may have opened, and hints are lossy by nature:
    /// `Notify::notified()` only resolves once per stored permit, and the
    /// boundary watcher drops a wake when nobody is listening. Making the pass
    /// depend on receiving a hint meant the queue could park forever after a
    /// lost notification, an interrupted-then-resumed round, or a wake that
    /// arrived while the channel was full.
    async fn handle_followup_wake(&mut self, wake_target: String) {
        if self.session.id().await == wake_target && self.lifecycle.was_interrupted() {
            self.followup_queue.set_paused(&wake_target, true);
            crate::handlers::handlers_chat::emit_queue_snapshot(
                &self.resp_tx,
                &self.followup_queue,
                &wake_target,
            );
        }
        self.deliver_completed_subagents().await;
        ship_queued_follow_ups(
            &self.agent,
            &self.session,
            &self.lifecycle,
            &self.resp_tx,
            &self.shared_config,
            &mut self.followup_queue,
            &self.followup_wake_tx,
            Some(&mut self.titler),
        )
        .await;
    }

    async fn deliver_completed_subagents(&mut self) {
        let session_id = self.session.id().await;
        let pending = self
            .background_jobs
            .pending_outcomes_for_session(&session_id);
        let mut enqueued = false;
        for entry in pending {
            let nuo_protocol::JobSpec::Subagent {
                description, role, ..
            } = &entry.outcome.spec
            else {
                continue;
            };
            let claimed = self
                .background_jobs
                .claim_outcomes_for_job(&entry.outcome.job_id);
            if claimed.is_empty() {
                continue;
            }
            let status = match &entry.outcome.state {
                nuo_protocol::JobState::Succeeded { .. } => "succeeded",
                nuo_protocol::JobState::Failed { .. } => "failed",
                nuo_protocol::JobState::Killed { .. } => "killed",
                nuo_protocol::JobState::TimedOut { .. } => "timed_out",
                _ => "completed",
            };
            // The description is parent-model-authored and the summary is the
            // child's; neither may shape the message. One renderer, escaped
            // attributes, neutralized body.
            let text = nuo_protocol::subagent_result(
                &entry.outcome.job_id.0,
                role,
                description,
                status,
                &entry.outcome.summary,
            )
            .render();
            let now_ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as u64;
            let msg = nuo_protocol::QueuedMessage {
                id: format!("subagent_{}", entry.outcome.job_id.0),
                text,
                display_text: Some(format!(
                    "[Background subagent ({role}) finished: {description}]"
                )),
                images: Vec::new(),
                sent_at_ms: Some(now_ms),
            };
            self.followup_queue.enqueue(&session_id, msg);
            enqueued = true;
        }
        if enqueued {
            crate::handlers::handlers_chat::emit_queue_snapshot(
                &self.resp_tx,
                &self.followup_queue,
                &session_id,
            );
            ship_queued_follow_ups(
                &self.agent,
                &self.session,
                &self.lifecycle,
                &self.resp_tx,
                &self.shared_config,
                &mut self.followup_queue,
                &self.followup_wake_tx,
                Some(&mut self.titler),
            )
            .await;
        }
    }

    /// Dispatch one request and run the post-dispatch reconcile/projection.
    ///
    /// The config and provider-usage write guards are acquired here, before
    /// dispatch, and stay alive through the post-dispatch work — exactly the
    /// scope they had when the whole match lived inline in the loop.
    async fn handle_request(&mut self, req: AgentRequest) {
        // `[INV-OUTBOX-07]` — the ship pass is a per-iteration invariant, not
        // a branch of the wake arm.
        //
        // Everything it needs is checkable here (`is_running`, `is_paused`,
        // queue depth), and this loop iterates on every request, every wake,
        // and every background completion — so the queue cannot be left
        // parked by a missed notification, and a `resume` cannot be
        // overtaken by a request that was already queued on the channel.
        // It runs for every iteration *except* when the request about to be
        // dispatched will start a round itself; that path decides inline.
        if !request_starts_a_round(&req) {
            ship_queued_follow_ups(
                &self.agent,
                &self.session,
                &self.lifecycle,
                &self.resp_tx,
                &self.shared_config,
                &mut self.followup_queue,
                &self.followup_wake_tx,
                Some(&mut self.titler),
            )
            .await;
        }
        let pre_session_id = self.session.id().await;
        let pre_provider = self.agent.provider.provider_id();
        let pre_model = self.agent.provider.model();
        // Requests that own the round lifecycle close their own activity
        // resolution: the round task (or the shell-command round) always
        // emits a terminal `HarnessState(Idle)` on exit. Every other
        // request is a control-plane op that does not. The TUI no longer
        // arms optimistic activity state for control-plane dispatches at
        // all (a command is outside the round state machine),
        // but other frontends may still paint their own optimistic
        // state, so the driver keeps reconciling every non-round request
        // back to the authoritative harness state — see the reconcile
        // below the match and /0110.
        let reconcile_activity = needs_activity_reconcile(&req, &self.lifecycle).await;
        let may_mutate_context = request_may_mutate_context(&req);
        let shared_config = Arc::clone(&self.shared_config);
        let shared_provider_usage = Arc::clone(&self.shared_provider_usage);
        let mut config = shared_config.write().await;
        let mut provider_usage = shared_provider_usage.write().await;
        self.dispatch(req, &mut config, &mut provider_usage).await;

        // Activity-state reconcile
        // Round-owned requests resolve themselves via the round task's
        // terminal `HarnessState(Idle)`. Control-plane requests must be
        // resolved here instead: re-publish the authoritative harness
        // state now that the handler has run. When a round is live the
        // reconcile is a no-op (the round's own events own the display —
        // and re-emitting a running snapshot would reset the TUI's round
        // timer/turn counters); when idle it is `HarnessState(Idle)`,
        // which the TUI maps to "collapse the activity bar". This keeps
        // "every dispatched request lands the harness back in its
        // authoritative state" a structural invariant regardless of what
        // a frontend optimistically painted (the TUI itself no longer
        // arms anything for control-plane dispatches — — so for
        // it this reconcile is a no-op safety net).
        if reconcile_activity {
            send_harness_state_for_session(
                &self.resp_tx,
                &self.session.id().await,
                &self.agent,
                &self.session,
                LoopStatus::Idle,
            )
            .await;
        }

        // Re-publish a session-scoped projection only when the AI-visible
        // context actually changed this request (session switch, `/new`,
        // `/compact`, provider/tool/skill change, …). Control-plane commands
        // (like `/delegate`, `/help`, UI queries) never compute token estimates,
        // keeping the driver event loop zero-stall.
        let post_session_id = self.session.id().await;
        let provider_or_model_changed = pre_provider != self.agent.provider.provider_id()
            || pre_model != self.agent.provider.model();
        let session_changed = post_session_id != pre_session_id;

        if session_changed {
            self.titler.abort();
            self.token_ledger
                .restore_session(&post_session_id, self.session.request_usage_records().await);
            self.token_ledger
                .restore_round_summaries(&post_session_id, self.session.round_summaries().await);
            self.token_ledger
                .set_active_session(post_session_id.clone());
            self.agent.set_thread_id(post_session_id.clone());
            self.agent
                .restore_round_count(self.session.round_counter().await);
            // D4: a switched-to session may itself carry crash
            // residue; classify it durably now that its store is live.
            if let Err(error) = self.session.settle_abandoned_attempts().await {
                tracing::warn!(%error, "could not settle abandoned request attempts");
            }
        }

        if session_changed || provider_or_model_changed || may_mutate_context {
            let post_projection = self
                .agent
                .estimate_next_request_tokens(&self.session.model_window().await)
                .total_tokens;
            let _ = self.resp_tx.send(round_response(
                &post_session_id,
                nuo_protocol::RoundEvent::ContextTokens(nuo_protocol::ContextTokenSnapshot::new(
                    post_projection,
                    nuo_protocol::ContextTokenSource::Projection,
                )),
            ));
        }
    }

    /// Route a request to the handler family that owns it.
    async fn dispatch(
        &mut self,
        req: AgentRequest,
        config: &mut nuo_persistence::config::Config,
        provider_usage: &mut crate::providers::ProviderState,
    ) {
        match req {
            AgentRequest::Prompt { .. }
            | AgentRequest::Steer { .. }
            | AgentRequest::CancelSteer { .. }
            | AgentRequest::FollowUp { .. }
            | AgentRequest::QueueRemove { .. }
            | AgentRequest::QueueClear { .. }
            | AgentRequest::QueueReorder { .. }
            | AgentRequest::QueueSnapshot { .. }
            | AgentRequest::QueuePaused { .. }
            | AgentRequest::CompleteComposer { .. } => self.handle_chat(req, &*config).await,
            AgentRequest::Interrupt
            | AgentRequest::InterruptSubagent { .. }
            | AgentRequest::PermissionReply { .. }
            | AgentRequest::UserQuestionReply { .. }
            | AgentRequest::StdinReply { .. }
            | AgentRequest::RevokePermission { .. }
            | AgentRequest::ClearAllPermissions
            | AgentRequest::ToggleTool { .. } => self.handle_permissions(req, &*config).await,
            AgentRequest::SwitchConnection { .. }
            | AgentRequest::RegisterProvider { .. }
            | AgentRequest::AddConnection { .. }
            | AgentRequest::ConnectConnection { .. }
            | AgentRequest::RenameConnection { .. }
            | AgentRequest::AuthorizeOAuth { .. }
            | AgentRequest::CancelAuthorizeOAuth
            | AgentRequest::EditConnection { .. }
            | AgentRequest::IncludeModel { .. }
            | AgentRequest::ExcludeModel { .. }
            | AgentRequest::ClearModelRule { .. }
            | AgentRequest::SetModelCapabilities { .. }
            | AgentRequest::EditConnectionModel { .. }
            | AgentRequest::DeleteConnection { .. }
            | AgentRequest::ToggleFavorite { .. }
            | AgentRequest::SetDefaultModel { .. } => {
                self.handle_provider(req, config, provider_usage).await
            }
            AgentRequest::RefreshProviderModels
            | AgentRequest::QueryConnectionDetail { .. }
            | AgentRequest::QueryAllConnectionsUsage { .. }
            | AgentRequest::QueryProviderQuotas { .. } => {
                self.handle_provider_query(req, provider_usage.clone())
                    .await
            }
            AgentRequest::DeleteThread { .. }
            | AgentRequest::CheckThreadsExist { .. }
            | AgentRequest::RenameThread { .. }
            | AgentRequest::QueryThreadDetail { .. }
            | AgentRequest::QueryThreadsOverview
            | AgentRequest::QueryThreadTree
            | AgentRequest::QueryTokenUsage { .. }
            | AgentRequest::QueryUsageStats { .. }
            | AgentRequest::QueryThreadContext
            | AgentRequest::QueryContextPlan
            | AgentRequest::ReloadRuntime
            | AgentRequest::EndThread => self.handle_thread_lifecycle(req, &*config).await,
            AgentRequest::TrustWorkspace { domains, decision } => {
                self.handle_trust_workspace(domains, decision).await
            }
            AgentRequest::SetWorkspaceTrust { domain, decision } => {
                self.handle_set_workspace_trust(domain, decision).await
            }
            AgentRequest::RevokeWorkspaceTrust => self.handle_revoke_workspace_trust().await,
            AgentRequest::SlashCommand(cmd) => self.handle_slash(cmd, config, provider_usage).await,
            AgentRequest::ToggleMcpServer { .. } | AgentRequest::ReconnectMcpServer { .. } => {
                self.handle_mcp(req, &*config).await
            }
            AgentRequest::QueryInputHistory
            | AgentRequest::RecordInputHistory { .. }
            | AgentRequest::DeleteInputHistoryEntry { .. }
            | AgentRequest::QueryRouteSettings { .. }
            | AgentRequest::SearchHistory { .. } => self.handle_history(req).await,
            AgentRequest::UpdateTuiLayout(_) | AgentRequest::UpdateTuiColorScheme { .. } => {
                // Retired Wire 50 requests. Never echo client data or acknowledge a save.
                let _ = self.resp_tx.send(AgentResponse::Error(
                    "Terminal preferences are local to the client".into(),
                ));
            }
            AgentRequest::QueryPluginConfig | AgentRequest::UpdatePluginConfig(_) => {
                self.handle_plugin_config(req, config).await
            }
        }
    }

    /// Chat/round requests: prompts, steering, and the follow-up queue.
    async fn handle_chat(&mut self, req: AgentRequest, config: &nuo_persistence::config::Config) {
        let agent = Arc::clone(&self.agent);
        let session = Arc::clone(&self.session);
        let resp_tx = self.resp_tx.clone();
        let lifecycle = Arc::clone(&self.lifecycle);
        match req {
            AgentRequest::CompleteComposer {
                request_id,
                text,
                cursor,
            } => {
                let _ = resp_tx.send(
                    self.completion_engine
                        .complete(request_id, text, cursor)
                        .await,
                );
            }
            AgentRequest::Prompt {
                text,
                images,
                sent_at_ms,
            } => {
                crate::handlers::handlers_chat::chat(
                    ChatEnv {
                        agent: &agent,
                        session: &session,
                        lifecycle: &lifecycle,
                        tx: &resp_tx,
                        config,
                    },
                    &mut self.titler,
                    text,
                    images,
                    sent_at_ms,
                )
                .await;
            }
            AgentRequest::Steer { thread_id, message } => {
                crate::handlers::handlers_chat::steer(
                    &agent, &session, &resp_tx, thread_id, message,
                )
                .await;
            }
            AgentRequest::CancelSteer {
                thread_id,
                input_id,
            } => {
                crate::handlers::handlers_chat::cancel_steer(
                    &agent, &session, &resp_tx, thread_id, input_id,
                )
                .await;
            }
            AgentRequest::FollowUp { thread_id, message } => {
                crate::handlers::handlers_chat::follow_up(
                    ChatEnv {
                        agent: &agent,
                        session: &session,
                        lifecycle: &lifecycle,
                        tx: &resp_tx,
                        config,
                    },
                    &mut self.followup_queue,
                    &self.followup_wake_tx,
                    Some(&mut self.titler),
                    thread_id,
                    message,
                )
                .await;
            }
            AgentRequest::QueueRemove {
                thread_id,
                input_id,
            } => {
                crate::handlers::handlers_chat::queue_remove(
                    &resp_tx,
                    &mut self.followup_queue,
                    thread_id,
                    input_id,
                )
                .await;
            }
            AgentRequest::QueueClear { thread_id } => {
                crate::handlers::handlers_chat::queue_clear(
                    &resp_tx,
                    &mut self.followup_queue,
                    thread_id,
                )
                .await;
            }
            AgentRequest::QueueReorder {
                thread_id,
                input_id,
                delta,
            } => {
                crate::handlers::handlers_chat::queue_reorder(
                    &resp_tx,
                    &mut self.followup_queue,
                    thread_id,
                    input_id,
                    delta,
                )
                .await;
            }
            AgentRequest::QueuePaused { thread_id, paused } => {
                crate::handlers::handlers_chat::queue_paused(
                    &resp_tx,
                    &mut self.followup_queue,
                    &self.followup_wake_tx,
                    thread_id,
                    paused,
                )
                .await;
            }
            AgentRequest::QueueSnapshot { thread_id } => {
                // A read, not a change: the snapshot is the same one every
                // mutation emits, so the client's projection is rebuilt from
                // the driver's record (attaching to a live session would
                // otherwise start empty while items sit queued).
                crate::handlers::handlers_chat::emit_queue_snapshot(
                    &resp_tx,
                    &self.followup_queue,
                    &thread_id,
                );
            }
            other => unreachable!("chat request routed to wrong handler: {other:?}"),
        }
    }

    /// Permission and human-reply requests, plus session tool toggles.
    async fn handle_permissions(
        &mut self,
        req: AgentRequest,
        config: &nuo_persistence::config::Config,
    ) {
        let agent = Arc::clone(&self.agent);
        let session = Arc::clone(&self.session);
        let resp_tx = self.resp_tx.clone();
        let lifecycle = Arc::clone(&self.lifecycle);
        let subagent_registry = Arc::clone(&self.subagent_registry);
        let skills_registry = Arc::clone(&self.skills_registry);
        let mcp_runtime = Arc::clone(&self.mcp_runtime);
        match req {
            AgentRequest::Interrupt => {
                crate::handlers::handlers_permission::interrupt(
                    &agent, &session, &resp_tx, &lifecycle,
                )
                .await;
            }
            AgentRequest::InterruptSubagent { call_id } => {
                // Scene-scoped interrupt: stop only the viewed
                // subagent — its token races its in-flight request, the
                // parent round and every sibling keep running. A no-op for
                // a finished or unknown call.
                crate::handlers::handlers_permission::interrupt_subagent(
                    &subagent_registry,
                    &call_id,
                );
            }
            AgentRequest::PermissionReply {
                request_id,
                decision,
                parent_call_id,
            } => {
                crate::handlers::handlers_permission::reply(
                    &agent,
                    &subagent_registry,
                    &resp_tx,
                    request_id,
                    decision,
                    parent_call_id,
                )
                .await;
            }
            AgentRequest::UserQuestionReply {
                request_id,
                answers,
                parent_call_id,
            } => {
                crate::handlers::handlers_permission::reply_question(
                    crate::handlers::handlers_permission::ReplyEnv {
                        agent: &agent,
                        subagent_registry: &subagent_registry,
                        resp_tx: &resp_tx,
                    },
                    request_id,
                    answers,
                    parent_call_id,
                )
                .await;
            }
            AgentRequest::StdinReply {
                request_id,
                text,
                parent_call_id,
            } => {
                crate::handlers::handlers_permission::reply_input(
                    crate::handlers::handlers_permission::ReplyEnv {
                        agent: &agent,
                        subagent_registry: &subagent_registry,
                        resp_tx: &resp_tx,
                    },
                    request_id,
                    text,
                    parent_call_id,
                )
                .await;
            }
            AgentRequest::RevokePermission { tool, scope } => {
                crate::handlers::handlers_thread::revoke_permission(
                    &agent,
                    &skills_registry,
                    &mcp_runtime,
                    config,
                    &resp_tx,
                    tool,
                    scope,
                );
            }
            AgentRequest::ClearAllPermissions => {
                crate::handlers::handlers_thread::clear_all_permissions(
                    &agent,
                    &skills_registry,
                    &mcp_runtime,
                    config,
                    &resp_tx,
                );
            }
            AgentRequest::ToggleTool { name, enabled } => {
                crate::handlers::handlers_thread::toggle_tool(
                    &agent,
                    &skills_registry,
                    &mcp_runtime,
                    config,
                    &resp_tx,
                    name,
                    enabled,
                );
            }
            other => unreachable!("permission request routed to wrong handler: {other:?}"),
        }
    }

    /// Thread lifecycle, thread reads, runtime reload, and the unreachable
    /// driver-queue `EndThread`.
    async fn handle_thread_lifecycle(
        &mut self,
        req: AgentRequest,
        config: &nuo_persistence::config::Config,
    ) {
        let agent = Arc::clone(&self.agent);
        let session = Arc::clone(&self.session);
        let resp_tx = self.resp_tx.clone();
        let skills_registry = Arc::clone(&self.skills_registry);
        let mcp_runtime = Arc::clone(&self.mcp_runtime);
        let token_ledger = Arc::clone(&self.token_ledger);
        match req {
            AgentRequest::DeleteThread { id } => {
                let session = session.clone();
                let resp_tx = resp_tx.clone();
                tokio::spawn(async move {
                    crate::handlers::handlers_thread::delete(&session, &resp_tx, id).await;
                });
            }
            AgentRequest::CheckThreadsExist { thread_ids } => {
                let session = session.clone();
                let resp_tx = resp_tx.clone();
                tokio::spawn(async move {
                    crate::handlers::handlers_thread::check_threads_exist(
                        &session, &resp_tx, thread_ids,
                    )
                    .await;
                });
            }
            AgentRequest::RenameThread { id, title } => {
                self.titler.abort_if_session(&id);
                let session = session.clone();
                let resp_tx = resp_tx.clone();
                tokio::spawn(async move {
                    crate::handlers::handlers_thread::rename(&session, &resp_tx, id, title).await;
                });
            }
            AgentRequest::QueryThreadDetail { id } => {
                let session = session.clone();
                let resp_tx = resp_tx.clone();
                tokio::spawn(async move {
                    crate::handlers::handlers_thread::detail(&session, &resp_tx, id).await;
                });
            }
            AgentRequest::QueryThreadsOverview => {
                let session = session.clone();
                let resp_tx = resp_tx.clone();
                tokio::spawn(async move {
                    crate::handlers::handlers_thread::overview(&session, &resp_tx).await;
                });
            }
            AgentRequest::QueryThreadTree => {
                // Keep id + tree capture ordered with session-switch
                // requests handled by this driver, so the tagged snapshot
                // can never pair one session's id with another's DAG.
                crate::handlers::handlers_thread::tree(&session, &resp_tx).await;
            }
            AgentRequest::QueryTokenUsage { thread_id } => {
                crate::handlers::handlers_thread::token_usage(&token_ledger, &resp_tx, thread_id);
            }
            AgentRequest::QueryUsageStats { event_cap } => {
                crate::handlers::handlers_thread::usage_stats(
                    self.session.persistence().clone(),
                    &resp_tx,
                    event_cap,
                )
                .await;
            }
            AgentRequest::QueryThreadContext => {
                crate::handlers::handlers_thread::query_context(
                    &agent,
                    &skills_registry,
                    &mcp_runtime,
                    config,
                    &resp_tx,
                );
            }
            AgentRequest::QueryContextPlan => {
                // The id and the plan must be captured together: a session
                // switch between them would pair one thread's id with another
                // thread's context, and the client would install it.
                let session_id = session.id().await;
                crate::handlers::handlers_thread::context_plan(&agent, &resp_tx, session_id);
            }
            AgentRequest::ReloadRuntime => {
                // Level 1 (soft reload): re-read the domain
                // configuration and re-sync MCP servers + skills without
                // disturbing the connection or any in-flight round.
                let effective = nuo_persistence::config::Config::load();
                let mcp_clone = mcp_runtime.clone();
                let skills_clone = skills_registry.clone();
                tokio::spawn(async move {
                    let _ = mcp_clone.reconfigure(effective.mcp).await;
                    skills_clone.reload().await;
                });
                let _ = resp_tx.send(round_response(
                    &session.id().await,
                    nuo_protocol::RoundEvent::Notice(nuo_protocol::AgentNotice::command_ack(
                        "Runtime reloaded: configuration, credentials, MCP servers, and skills.",
                    )),
                ));
            }
            AgentRequest::EndThread => {
                // Unreachable in the normal topology: the WS attach path
                // intercepts `EndThread` at the connection layer
                // (serve.rs) precisely so it cannot queue behind work
                // the teardown is about to cancel. This arm exists only
                // for completeness / future in-process embedders.
                tracing::warn!(
                    "thread_driver: EndThread reached the driver queue; the \
                     connection layer should have intercepted it"
                );
            }
            other => unreachable!("thread request routed to wrong handler: {other:?}"),
        }
    }

    /// Slash-command dispatch (extension point plus built-in commands).
    async fn handle_slash(
        &mut self,
        cmd: String,
        config: &mut nuo_persistence::config::Config,
        provider_usage: &mut crate::providers::ProviderState,
    ) {
        let agent = Arc::clone(&self.agent);
        let session = Arc::clone(&self.session);
        let mcp_runtime = Arc::clone(&self.mcp_runtime);
        let workspace_security = Arc::clone(&self.workspace_security);
        let shared_additional_roots = self.shared_additional_roots.clone();
        let shared_confinement = self.shared_confinement.clone();
        let resp_tx = self.resp_tx.clone();
        let lifecycle = Arc::clone(&self.lifecycle);
        let provider_for_task = Arc::clone(&self.provider_for_task);
        let skills_registry = Arc::clone(&self.skills_registry);
        let req_tx_for_commands = self.req_tx_for_commands.clone();
        let startup = self.startup.clone();
        let extra_commands = Arc::clone(&self.extra_commands);
        let background_jobs = self.background_jobs.clone();
        crate::handlers::handlers_slash::dispatch(
            cmd,
            SlashEnv {
                config,
                agent: &agent,
                mcp_runtime: &mcp_runtime,
                workspace_security: &workspace_security,
                shared_additional_roots: &shared_additional_roots,
                shared_confinement: &shared_confinement,
                resp_tx: &resp_tx,
                session: &session,
                lifecycle: &lifecycle,
                provider_for_task: &provider_for_task,
                provider_usage,
                skills_registry: &skills_registry,
                req_tx_for_commands: &req_tx_for_commands,
                startup: &startup,
                extra_commands: &extra_commands,
                background_jobs: &background_jobs,
            },
        )
        .await;
    }

    /// Abort any background tasks still owned by the loop.
    fn shutdown(&mut self) {
        self.titler.abort();
        if let Some(task) = self.active_oauth_task.take() {
            task.abort();
        }
        if let Some(task) = self.active_catalog_sync_task.take() {
            task.abort();
        }
    }
}

impl ThreadDriver {
    /// Run the session to completion, exiting when the request channel closes.
    ///
    /// The driver is destructured into `DriverCtx`, which carries the
    /// long-lived locals across requests; `run` then dispatches each request
    /// to its family handler.
    pub async fn run(self) {
        DriverCtx::from_driver(self).run().await;
    }
}

mod aux_handlers;

#[cfg(test)]
mod tests;
