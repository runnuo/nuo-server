pub(super) use super::monitor::base_row;
use super::*;

/// Validate and normalize a client-supplied workspace path on this server host.
///
/// The server is the sole authority over workspaces: a declared path must be
/// absolute, exist, and be a directory on the server's filesystem before any
/// thread is claimed. Relative paths are rejected because the server daemon's
/// own working directory is arbitrary and not part of the client's contract.
pub(super) fn validate_workspace_path(raw: &std::path::Path) -> Result<PathBuf, String> {
    if raw.as_os_str().is_empty() {
        return Err("workspace path must not be empty".to_string());
    }
    if !raw.is_absolute() {
        return Err(format!(
            "workspace path '{}' must be an absolute path on this server",
            raw.display()
        ));
    }
    match std::fs::metadata(raw) {
        Ok(meta) if meta.is_dir() => Ok(nuo_host::paths::find_project_root(raw)),
        Ok(_) => Err(format!(
            "workspace path '{}' is not a directory",
            raw.display()
        )),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Err(format!(
            "workspace path '{}' does not exist on this server",
            raw.display()
        )),
        Err(error) => Err(format!(
            "cannot access workspace path '{}': {error}",
            raw.display()
        )),
    }
}

impl ThreadRegistry {
    pub async fn get(&self, session_id: &str) -> Option<Arc<HostedThread>> {
        self.sessions.lock().await.get(session_id).cloned()
    }

    /// Resolve a `Wire::Subscribe` target against an optional server-side
    /// workspace path.
    ///
    /// - `Some(path)`: the caller explicitly declared a workspace on this
    ///   server. The server validates it and forbids silently auto-binding a
    ///   session from another project.
    /// - `None`: no workspace was declared (e.g. a remote client without
    ///   `--project`). Fresh threads are created **unbound** (`workspace: None`)
    ///   rather than guessing the server daemon's own working directory.
    pub async fn resolve(
        &self,
        target: ThreadTarget,
        caller_project: Option<&std::path::Path>,
    ) -> ResolveOutcome {
        match target {
            ThreadTarget::New { options } => {
                self.create_session_outcome(
                    caller_project.map(std::path::Path::to_path_buf),
                    options.unwrap_or_default(),
                )
                .await
            }
            ThreadTarget::Attach { id: None } => self.resolve_auto(caller_project).await,
            ThreadTarget::Attach { id: Some(id) } => self.resolve_id(&id).await,
            // The picker carrier: a throwaway session whose only
            // job is to host the client's picker modal. The bootstrap skips
            // restore and hooks for it; `/sessions <id>` switches to the
            // real session through the ordinary re-attach path.
            ThreadTarget::Picker { options } => {
                let opts = options.unwrap_or_default();
                let role_id = opts.role.clone();
                let ws = match caller_project {
                    Some(raw) => match validate_workspace_path(raw) {
                        Ok(root) => Some(nuo_protocol::WorkspaceBinding::new(root)),
                        Err(message) => return ResolveOutcome::refused_untaxed(message),
                    },
                    None => None,
                };
                self.claim(
                    crate::composition::startup::ThreadStart::Picker,
                    SessionBinding {
                        workspace: ws,
                        role: role_id,
                    },
                    opts,
                )
                .await
                .map(ResolveOutcome::Welcome)
                .unwrap_or_else(|e| match e {
                    AssembleErr::NoHost => {
                        ResolveOutcome::refused_untaxed("this host cannot create sessions")
                    }
                    AssembleErr::AssembleFailed(e) => ResolveOutcome::refused_untaxed(format!(
                        "could not open the session picker: {e}"
                    )),
                })
            }
        }
    }

    pub async fn host(&self, entry: HostedThread) -> AttachHandle {
        let entry = Arc::new(entry);
        let id = entry.session.id().await;
        let tracker = entry.tracker.clone();
        self.publish(MonitorEvent::ThreadAdded(tracker.lock().await.row()))
            .await;
        self.sessions.lock().await.insert(id, entry.clone());
        AttachHandle::Hosted(entry)
    }

    async fn resolve_auto(&self, caller_project: Option<&std::path::Path>) -> ResolveOutcome {
        let resolved_project = match caller_project {
            Some(raw) => match validate_workspace_path(raw) {
                Ok(root) => Some(root),
                Err(message) => return ResolveOutcome::refused_untaxed(message),
            },
            None => None,
        };

        // Prefer the caller's own project's sessions when a project was
        // declared; only when that project has none do we consider the global
        // set, and only an undeclared caller auto-binds a lone global session.
        //
        // The lock is released before any overview read: `overview_of` opens a
        // SQLite summary through `spawn_blocking`, and holding the registry
        // mutex across it stalled every control verb for the duration.
        let (mine, total) = {
            let map = self.sessions.lock().await;
            let mine: Vec<Arc<HostedThread>> = match resolved_project.as_deref() {
                Some(project) => map
                    .values()
                    .filter(|e| e.workspace_root.as_deref() == Some(project))
                    .cloned()
                    .collect(),
                None => Vec::new(),
            };
            (mine, map.len())
        };
        match mine.len() {
            1 => return ResolveOutcome::Welcome(AttachHandle::Hosted(mine[0].clone())),
            n if n > 1 => {
                return ResolveOutcome::Pick {
                    sessions: self.overview_arcs(&mine).await,
                };
            }
            _ => {}
        }
        // A build already in flight in the caller's project is joinable: the
        // second attacher gets the same id and current phase instead of
        // minting a duplicate session.
        if let Some(project) = resolved_project.as_deref()
            && let Some(pending) = {
                let map = self.building.lock().await;
                map.values()
                    .find(|p| p.workspace_root.as_deref() == Some(project))
                    .cloned()
            }
        {
            return ResolveOutcome::Welcome(AttachHandle::Building(pending));
        }
        if total == 0 {
            return self
                .create_session_outcome(
                    resolved_project,
                    nuo_protocol::ThreadInitOptions::default(),
                )
                .await;
        }
        let entries: Vec<Arc<HostedThread>> = {
            let map = self.sessions.lock().await;
            map.values().cloned().collect()
        };
        if total == 1 && resolved_project.is_none() {
            // An undeclared caller (no project specified) auto-binds the lone
            // hosted session; a declared project gets the picker so we never
            // silently cross-bind project A into project B.
            return ResolveOutcome::Welcome(AttachHandle::Hosted(entries[0].clone()));
        }
        ResolveOutcome::Pick {
            sessions: self.overview_arcs(&entries).await,
        }
    }

    async fn resolve_id(&self, id: &str) -> ResolveOutcome {
        if let Some(entry) = self.sessions.lock().await.get(id).cloned() {
            return ResolveOutcome::Welcome(AttachHandle::Hosted(entry));
        }
        if let Some(pending) = self.building.lock().await.get(id).cloned() {
            return ResolveOutcome::Welcome(AttachHandle::Building(pending));
        }
        if self.params.is_none() {
            // No host: nothing can ever assemble this id on this server.
            return ResolveOutcome::refused(
                nuo_protocol::ERR_SESSION_GONE,
                format!("session '{id}' is not hosted on this server"),
            );
        }
        // Lazy resume resolves the session's own durable binding (scope +
        // workspace) so an unbound session is reachable from any caller
        // (0220), not only the caller's workspace.
        //
        // `[INV-ATTACH-01]`: no hosted entry **and** no durable binding is the
        // one case the server can prove is unrecoverable — the session is gone,
        // so the client must retire the tab that names it.
        let binding = match async {
            nuo_persistence::thread::catalog::binding(self.storage.database()?, id.to_owned()).await
        }
        .await
        {
            Ok(Some((workspace, role))) => SessionBinding { workspace, role },
            Ok(None) => {
                return ResolveOutcome::refused(
                    nuo_protocol::ERR_SESSION_GONE,
                    format!("session '{id}' no longer exists"),
                );
            }
            Err(error) => {
                return ResolveOutcome::refused(
                    nuo_protocol::ERR_SESSION_UNRESUMABLE,
                    format!("could not read session binding: {error}"),
                );
            }
        };
        match self
            .claim(
                crate::composition::startup::ThreadStart::Resume(id.to_string()),
                binding,
                nuo_protocol::ThreadInitOptions::default(),
            )
            .await
        {
            Ok(handle) => ResolveOutcome::Welcome(handle),
            Err(AssembleErr::NoHost) => ResolveOutcome::refused(
                nuo_protocol::ERR_SESSION_GONE,
                format!("session '{id}' is not hosted on this server"),
            ),
            // The session exists durably but could not be claimed: a retry may
            // work, so the tab must be *kept* and the failure surfaced
            // (`ERR_SESSION_UNRESUMABLE`).
            Err(AssembleErr::AssembleFailed(e)) => ResolveOutcome::refused(
                nuo_protocol::ERR_SESSION_UNRESUMABLE,
                format!("could not resume session {id}: {e}"),
            ),
        }
    }

    /// Claim a session identity and start its harness assembly in the
    /// background.
    ///
    /// `[INV-ATTACH-03]`: everything before the returned handle is
    /// bounded local work — binding resolution, a store open that does not load
    /// the transcript, channel construction, and spawning the build task. No
    /// network I/O, no agent, no skills, no hooks, no transcript read.
    pub(super) async fn claim(
        &self,
        mut startup: crate::composition::startup::ThreadStart,
        binding: SessionBinding,
        init_options: nuo_protocol::ThreadInitOptions,
    ) -> Result<AttachHandle, AssembleErr> {
        // A purge owns the write side: no claim may insert a driver between
        // the purge's liveness probe and its durable delete.
        let _purge_guard = self.purge_gate.read().await;
        let HostParams { identity, preset } =
            self.params.as_ref().ok_or(AssembleErr::NoHost)?.clone();
        // 0226: a persona overrides the server's fixed identity and
        // preset. An explicit selection (`init_options.persona`) also applies
        // the persona's workspace policy; a resume uses the stored workspace
        // binding unchanged. `workspace = None` is the unbound set.
        let mut identity = identity;
        let mut preset = preset;
        let workspace = binding.workspace;
        // Orthogonal Role & Workspace: role selection resolves a
        // pure capability profile and never mutates or rejects the workspace.
        let role_selected = match init_options.role.clone() {
            Some(role) => Some(nuo_plugin_host::roles::canonical_role_id(&role).map_err(
                |error| {
                    AssembleErr::AssembleFailed(Box::new(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        error,
                    )))
                },
            )?),
            None => None,
        };
        let role_id = role_selected.clone().or(binding.role);

        // `--resume`: pick the most recent thread matching the requested role
        // (if any) and workspace context.
        if init_options.resume && matches!(startup, crate::composition::startup::ThreadStart::Fresh)
        {
            let filter = nuo_protocol::ThreadFilter {
                role: role_selected.clone(),
                workspace: workspace.as_ref().map(|b| b.root.clone()),
            };
            if let Some(id) =
                nuo_persistence::thread::catalog::latest(self.storage.database()?, filter).await?
            {
                startup = crate::composition::startup::ThreadStart::Resume(id);
            }
        }

        // Hermetic session manifest restoration:
        // If resuming an existing session, restore directly from its stored manifest.
        let resumed_session_id = match &startup {
            crate::composition::startup::ThreadStart::Resume(id) => Some(id.as_str()),
            _ => None,
        };
        let mut manifest = match resumed_session_id {
            Some(id) => {
                nuo_persistence::thread::catalog::manifest(self.storage.database()?, id.to_owned())
                    .await?
            }
            None => None,
        };

        if let Some(ref manifest) = manifest {
            let role_identity = manifest.identity.clone();
            let mut role = nuo_protocol::AgentRoleProfile::with_identity(
                manifest.role_id.clone(),
                role_identity.clone(),
            );
            let mut admitted_tools = manifest.tools.clone();
            if manifest.role_id == "developer" {
                admitted_tools.retain(|t| t != "recall_memory");
            }
            role.tools = nuo_protocol::ToolSelection::from_allowlist(&admitted_tools);
            role.admit_mcp = manifest.admit_mcp.clone();
            role.permissions = manifest.permissions.clone();
            identity = role_identity;
            preset = role;
        } else if let Some(role_id) = role_id.as_deref() {
            if let Some(plugin) = nuo_plugin_host::roles::RolePluginRegistry::load_one(role_id) {
                manifest = Some(nuo_plugin_host::roles::manifest_for_plugin(&plugin));
                let role_identity = plugin.identity();
                let mut role = nuo_protocol::AgentRoleProfile::with_identity(
                    plugin.manifest.id.clone(),
                    role_identity.clone(),
                );
                role.tools = nuo_protocol::ToolSelection::from_allowlist(
                    &plugin.manifest.capabilities.tools,
                );
                role.permissions = plugin.manifest.permissions.clone();
                identity = role_identity;
                preset = role;
            } else if let Some(builtin) = nuo_protocol::MainAgentRole::parse(role_id) {
                let role = nuo_protocol::AgentRoleProfile::from_role(builtin, &identity);
                identity = role.identity.clone();
                preset = role;
            } else {
                return Err(AssembleErr::AssembleFailed(Box::new(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    format!("unknown role '{role_id}'"),
                ))));
            }
        }
        let workspace_root = workspace.as_ref().map(|binding| binding.root.clone());
        // The session's lifetime token: shared by the build task and the
        // background `/schedule` scheduler inside the assemble.
        let cancel = CancellationToken::new();
        // Per-session channel accounting — attach/detach on the
        // WS layer keeps this fresh; the agent reads it live.
        let human_channel = Arc::new(nuo_agent::HumanChannel::default());
        // The client-facing bus exists before Welcome: a build-phase event is
        // buffered for every attacher that subscribes during the claim window.
        let (events_tx, _) = broadcast::channel::<AgentResponse>(4096);
        // Defensive request buffer: a rogue client may send before `Ready`;
        // the build task drains this into the agent's inbox once it exists.
        let (client_tx, client_rx) = mpsc::channel::<AgentRequest>(SESSION_REQUEST_BUFFER);
        let sync_buffer = Arc::new(Mutex::new(AttachSyncBuffer::new()));
        let (phase_tx, _) = tokio::sync::watch::channel(nuo_protocol::ThreadPhase::Preparing {
            stage: nuo_protocol::PrepareStage::Thread,
        });
        // Claiming the store is bounded: `for_workspace` creates the session
        // directory and pins an id; it does not load the transcript. Resume
        // does that inside the build task, after Welcome. It runs on the
        // blocking pool so the async worker is never parked by directory and
        // role-manifest I/O.
        let store_workspace = workspace.clone();
        let store_role = role_id.clone();
        let writer = self.storage.database()?.clone();
        let providers = self.shared_provider_usage.clone();
        let (store, provider_state) = tokio::task::spawn_blocking(move || {
            let state = providers
                .get_or_init(|| {
                    Arc::new(tokio::sync::RwLock::new(
                        crate::providers::ProviderState::load(writer.clone()),
                    ))
                })
                .clone();
            let session = ThreadSession::for_workspace(
                writer,
                store_workspace,
                manifest.unwrap_or_else(|| {
                    nuo_plugin_host::roles::resolve_role_manifest(store_role.as_deref())
                }),
            );
            (session, state)
        })
        .await
        .map_err(|error| {
            AssembleErr::AssembleFailed(Box::new(std::io::Error::other(format!(
                "session store open task failed: {error}"
            ))))
        })?;
        let store = Arc::new(store);
        let effective_confined = role_id
            .as_deref()
            .map(|id| {
                crate::composition::role_plugins::effective_role_default_confined(
                    id,
                    store.persistence(),
                )
            })
            .unwrap_or(true)
            && init_options.confined;
        let session_id = match &startup {
            crate::composition::startup::ThreadStart::Resume(id) => id.clone(),
            _ => store.id().await,
        };
        let pending = Arc::new(PendingSession {
            id: session_id.clone(),
            workspace_root: workspace_root.clone(),
            role: role_id.clone().unwrap_or_else(|| "developer".to_string()),
            events: events_tx,
            req_tx: client_tx,
            phase: Arc::new(phase_tx),
            cancel: cancel.clone(),
            done: Arc::new(tokio::sync::Semaphore::new(0)),
            human_channel: human_channel.clone(),
            sync_buffer,
            promoted: Arc::new(std::sync::OnceLock::new()),
            started_at: std::time::Instant::now(),
        });
        let phase_sink: crate::composition::bootstrap::PhaseSink = {
            let pending = Arc::downgrade(&pending);
            Arc::new(move |stage| {
                let Some(pending) = pending.upgrade() else {
                    return;
                };
                let phase = nuo_protocol::ThreadPhase::Preparing { stage };
                if !pending.phase.send_if_modified(|current| {
                    if !matches!(current, nuo_protocol::ThreadPhase::Preparing { .. }) {
                        return false;
                    }
                    *current = phase.clone();
                    true
                }) {
                    return;
                }
                let _ = pending.events.send(AgentResponse::ThreadPhase(
                    nuo_protocol::ThreadPhaseUpdate {
                        thread_id: pending.id.clone(),
                        phase,
                    },
                ));
            })
        };
        let params = BootstrapParams {
            identity,
            preset,
            startup: startup.clone(),
            project_root: workspace_root,
            role: role_id,
            unattended: init_options.unattended,
            confined: effective_confined,
            human_channel: Some(human_channel),
            teardown_token: Some(cancel),
            shared_config: Some(self.shared_config.clone()),
            shared_provider_usage: Some(provider_state),
            shared_fs_watcher: self.shared_fs_watcher(),
            phase_sink: Some(phase_sink),
        };
        // Always acquire building before sessions when both are needed.
        // Recheck after opening the store: another claim can win during I/O.
        {
            let mut building = self.building.lock().await;
            if let Some(existing) = building.get(&session_id) {
                return Ok(AttachHandle::Building(existing.clone()));
            }
            if let Some(existing) = self.sessions.lock().await.get(&session_id) {
                return Ok(AttachHandle::Hosted(existing.clone()));
            }
            building.insert(session_id, pending.clone());
        }
        let resume_code = matches!(startup, crate::composition::startup::ThreadStart::Resume(_))
            .then_some(nuo_protocol::ERR_SESSION_UNRESUMABLE);
        let registry = self.clone();
        let build_pending = pending.clone();
        let build_done = pending.done.clone();
        tokio::spawn(async move {
            registry
                .build(build_pending, store, params, client_rx, resume_code)
                .await;
            build_done.add_permits(1);
        });
        Ok(AttachHandle::Building(pending))
    }

    async fn build(
        self,
        pending: Arc<PendingSession>,
        store: Arc<ThreadSession>,
        params: BootstrapParams,
        client_rx: mpsc::Receiver<AgentRequest>,
        resume_code: Option<&'static str>,
    ) {
        let assembled = tokio::time::timeout(BUILD_BUDGET, async {
            crate::composition::bootstrap::assemble_with_store(store, params)
                .await
                .map_err(|error| error.to_string())
        })
        .await;
        let boot = match assembled {
            Ok(Ok(boot)) => boot,
            Ok(Err(message)) => {
                self.fail_building(&pending, resume_code, message).await;
                return;
            }
            Err(_) => {
                self.fail_building(
                    &pending,
                    resume_code,
                    format!("session assembly exceeded {BUILD_BUDGET:?}"),
                )
                .await;
                return;
            }
        };
        if let Err(error) = self.finish_hosted(pending.clone(), boot, client_rx).await {
            self.fail_building(&pending, resume_code, error).await;
        }
    }

    async fn fail_building(
        &self,
        pending: &Arc<PendingSession>,
        code: Option<&'static str>,
        message: String,
    ) {
        let mut building = self.building.lock().await;
        if !building
            .get(&pending.id)
            .is_some_and(|entry| Arc::ptr_eq(entry, pending))
        {
            return;
        }
        building.remove(&pending.id);
        let phase = nuo_protocol::ThreadPhase::Failed {
            code: code.map(str::to_string),
            message: message.clone(),
        };
        pending.phase.send_replace(phase.clone());
        let _ = pending.events.send(AgentResponse::ThreadPhase(
            nuo_protocol::ThreadPhaseUpdate {
                thread_id: pending.id.clone(),
                phase,
            },
        ));
        tracing::warn!(session = %pending.id, error = %message, "hosted session assembly failed");
    }

    async fn finish_hosted(
        &self,
        pending: Arc<PendingSession>,
        boot: crate::composition::bootstrap::Bootstrap,
        client_rx: mpsc::Receiver<AgentRequest>,
    ) -> Result<(), String> {
        // A purge or an explicit cancel may have removed the claim while the
        // build was assembling. Never promote a cancelled build: doing so
        // would resurrect a thread the operator already deleted.
        if pending.cancel.is_cancelled() {
            return Ok(());
        }
        let session = boot.session.clone();
        let session_id = session.id().await;
        // Mesh registration: the session's master joins the server
        // mesh at `session/<id>`, parented to the Hypervisor. Failure is not
        // session-fatal (mesh delivery is fail-open observability), so a
        // duplicate registration simply replaces the mailbox.
        let mailbox_handle = self
            .register_session_mailbox(&session_id, &pending.events, &pending.cancel)
            .await;
        // step 8 / wire ACP collaboration tools into the
        // live agent through its dynamic-tool sink (the same seam MCP uses).
        #[cfg(feature = "collaboration")]
        {
            if let (Ok(addr), Some(mailbox)) = (
                crate::acp::AgentAddress::parse(&format!("agent://local/session/{session_id}")),
                mailbox_handle,
            ) {
                let ctx = Arc::new(crate::acp::AcpToolContext::for_fabric(
                    addr,
                    self.fabric.clone(),
                    mailbox,
                    std::time::Duration::from_secs(120),
                ));
                let acp_tools = crate::acp::create_acp_tools(ctx);
                boot.agent.dynamic_tool_sink().replace("acp", acp_tools);
            }
        }
        #[cfg(not(feature = "collaboration"))]
        {
            let _ = mailbox_handle;
        }
        let req_tx = boot.req_tx.clone();
        let command_catalog = boot.command_catalog.clone();
        let events_tx = pending.events.clone();
        let tap = events_tx.downgrade();
        let tap_cancel = pending.cancel.clone();
        let mut rr = boot.resp_rx;

        // Monitor wiring: seed the tracker from the session header,
        // then fold every broadcast response into the row and publish diffs.
        // A lazily-resumed session whose round was cut off mid-flight will
        // re-drive from the first `TurnStarted` the driver emits, so the
        // tracker needs no transcript-tail heuristic — it starts Idle and
        // catches up from the live stream.
        let base = overview_of(&session, true).await;
        let tracker = Arc::new(Mutex::new(MonitorTracker::bootstrap(
            base_row(base, pending.workspace_root.as_deref(), &pending.role),
            ThreadActivity::Idle,
        )));
        let tracker_for_tap = tracker.clone();
        let monitor_bus = self.monitor.clone();
        let sync_buffer = pending.sync_buffer.clone();
        let sync_buffer_for_tap = sync_buffer.clone();
        let cross_for_tap = self.clone();
        let origin_for_tap = session_id.clone();
        tokio::spawn(async move {
            use futures::FutureExt;
            // `[INV-FLOW-03]`: publish a row only when it actually changed.
            // The tracker's projection reads no clock, so equality here is
            // exactly "something a panel renders is different". A streamed text
            // delta in a running round folds to the same row and publishes
            // nothing — the per-token monitor flood stops here.
            let mut published: Option<nuo_protocol::MonitoredThread> = None;
            // A provider may retain a response sender after driver teardown.
            // The session owns this relay, never the other way around.
            loop {
                let r = tokio::select! {
                    biased;
                    _ = tap_cancel.cancelled() => break,
                    r = rr.recv() => match r { Some(r) => r, None => break },
                };
                let Some(tap) = tap.upgrade() else { break };
                // Isolate per event (the "isolate" supervision policy): a
                // poison response costs one dropped frame, not the session's
                // entire observability path.
                let fold = std::panic::AssertUnwindSafe(async {
                    {
                        let mut guard = tracker_for_tap.lock().await;
                        guard.observe(&r);
                        let row = guard.row();
                        drop(guard);
                        if published.as_ref() != Some(&row) {
                            published = Some(row.clone());
                            let _ = monitor_bus.send(MonitorEvent::ThreadUpdated(row));
                        }
                    }
                    // Buffer the attach-sync events before broadcasting so a
                    // snapshot built after the driver's startup burst sees
                    // them. Latest-value semantics retain startup keys/picker
                    // state across turns.
                    if is_attach_sync_event(&r) {
                        let mut buf = sync_buffer_for_tap.lock().await;
                        buf.observe(&r);
                    }
                    if matches!(r, AgentResponse::ProviderPicker(_)) {
                        cross_for_tap
                            .broadcast_picker_to_other_sessions(&origin_for_tap, r.clone())
                            .await;
                    }
                    let _ = tap.send(r);
                });
                if let Err(payload) = fold.catch_unwind().await {
                    tracing::error!(
                        panic = %crate::daemon::task_fault_tolerance::panic_detail(payload),
                        "monitor tap panicked folding an event; dropped one event"
                    );
                }
            }
        });
        let cd = pending.cancel.clone();
        let driver = boot.driver;
        // Supervised driver spawn (the "evict" policy). The select arm keeps
        // kill_session's cancel semantics; the catch_unwind wrapper adds the
        // panic leg so a driver panic evicts the entry instead of leaving a
        // zombie that never drains requests.
        let crash_registry = self.clone();
        let crash_id = session_id.clone();
        let crash_events = events_tx.clone();
        let cancel_for_crash = pending.cancel.clone();
        let agent_for_crash = Some(boot.agent_for_session_end.clone());
        let driver_done = Arc::new(tokio::sync::Semaphore::new(0));
        let driver_done_signal = driver_done.clone();
        tokio::spawn(async move {
            use futures::FutureExt;
            let run = async {
                tokio::select! {
                    _ = cd.cancelled() => (),
                    _ = driver.run() => (),
                }
            };
            let outcome = std::panic::AssertUnwindSafe(run).catch_unwind().await;
            if let Err(payload) = outcome {
                let detail = crate::daemon::task_fault_tolerance::panic_detail(payload);
                tracing::error!(
                    session = %crash_id,
                    panic = %detail,
                    "session driver panicked; evicting the hosted session"
                );
                let _ = crash_events.send(AgentResponse::Error(format!(
                    "internal error: session driver panicked: {detail}"
                )));
                crash_registry
                    .evict_crashed_session(
                        &crash_id,
                        &cancel_for_crash,
                        crash_events.clone(),
                        agent_for_crash,
                    )
                    .await;
            }
            driver_done_signal.add_permits(1);
        });
        // Forward buffered/pre-Ready client requests into the agent inbox once
        // the driver exists. The channel is bounded, so an eager client applies
        // backpressure instead of growing server memory.
        let forward_tx = req_tx.clone();
        tokio::spawn(async move {
            let mut client_rx = client_rx;
            while let Some(request) = client_rx.recv().await {
                if forward_tx.send(request).await.is_err() {
                    break;
                }
            }
        });
        let hosted = Arc::new(HostedThread {
            workspace_root: pending.workspace_root.clone(),
            human_channel: pending.human_channel.clone(),
            security: boot.security.clone(),
            session: session.clone(),
            shared_confinement: boot.shared_confinement.clone(),
            req_tx,
            events: events_tx.clone(),
            cancel: pending.cancel.clone(),
            driver_done,
            tracker,
            sync_buffer,
            command_catalog,
            initial_provider: boot.initial_provider_name.clone(),
            initial_model: boot.initial_model_name.clone(),
            initial_effort: boot.initial_effort.clone(),
            initial_thinking: boot.initial_thinking,
            created_at: std::time::Instant::now(),
            agent_for_session_end: Some(boot.agent_for_session_end),
        });
        // Let the driver emit its startup state before the snapshot is read;
        // the snapshot remains authoritative for durable data and the client
        // follows it with live events.
        tokio::task::yield_now().await;
        let snapshot = crate::hosting::snapshot::build_full_session_snapshot(&hosted).await;
        let row = hosted.tracker.lock().await.row();
        // Cancellation may win while the snapshot is being assembled. Only
        // the current claim may publish, and promotion has no visibility gap.
        let mut building = self.building.lock().await;
        if !building
            .get(&pending.id)
            .is_some_and(|entry| Arc::ptr_eq(entry, &pending))
        {
            drop(building);
            pending.cancel.cancel();
            self.drop_session_mailbox(&session_id, &pending.events)
                .await;
            return Ok(());
        }
        let mut sessions = self.sessions.lock().await;
        building.remove(&pending.id);
        let _ = pending.promoted.set(Arc::downgrade(&hosted));
        sessions.insert(session_id.clone(), hosted);
        let _ = self.monitor.send(MonitorEvent::ThreadAdded(row));
        // `[INV-ATTACH-04]`: the authoritative snapshot is on the bus before
        // `Ready`. The promoted handle is already available to late joiners.
        pending.phase.send_modify(|phase| {
            let _ = events_tx.send(AgentResponse::ThreadSnapshot(Box::new(snapshot)));
            *phase = nuo_protocol::ThreadPhase::Ready;
            let _ = events_tx.send(AgentResponse::ThreadPhase(
                nuo_protocol::ThreadPhaseUpdate {
                    thread_id: session_id,
                    phase: phase.clone(),
                },
            ));
        });
        Ok(())
    }
}

#[allow(clippy::collapsible_if)]
pub(super) async fn overview_of(session: &ThreadSession, active: bool) -> ThreadOverview {
    let id = session.id().await;
    if let Ok(items) = session.list().await {
        if let Some(item) = items.into_iter().find(|i| i.id == id) {
            return ThreadOverview {
                id: item.id,
                title: item.title,
                overview: item.overview,
                created_at: item.created_at,
                updated_at: item.updated_at,
                message_count: item.message_count,
                active,
                parent_id: item.parent_id,
                origin: item.origin,
                digest: item.digest,
            };
        }
    }
    let mc = session.full_transcript().await.len();
    let digest = session.digest().await.0;
    let (real_title, _) = session.title().await;
    ThreadOverview {
        id,
        title: real_title,
        overview: String::new(),
        created_at: 0,
        updated_at: 0,
        message_count: mc,
        active,
        // Not on disk yet (never persisted or empty): no lineage to report.
        parent_id: None,
        origin: nuo_protocol::ThreadOrigin::Trunk,
        digest,
    }
}
