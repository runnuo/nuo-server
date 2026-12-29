//! The session server runtime: one process that owns every
//! session across every project for the user and serves them over the
//! control plane (owner-only native local IPC by default, TCP + bearer token
//! with `--public`) so TUI/CLI/web clients can drive, observe, and manage them.
//!
//! The standalone host runs in the foreground. The local supervisor owns its lifetime.
//!
//! # Lifecycle
//!
//! Shutdown here is a **budgeted state transition**, not an await chain:
//!
//! 1. Any trigger (SIGINT/SIGTERM/SIGHUP, the `Shutdown` control verb, the
//!    idle-exit timer, a fatal startup error) funnels into one
//!    [`ShutdownGate`]; the first reason latches.
//! 2. The drain runs in phases under a total grace budget
//!    (`[server] shutdown_grace_secs`): pull the discovery advertisement,
//!    stop accepting, close live connections, tear every session down
//!    concurrently with per-hook deadlines.
//! 3. Every phase checks `gate.forced()` (a second signal skips the rest)
//!    and the remaining budget; the force path aborts stragglers, runs the
//!    RAII cleanup (discovery lease, local-listener guard), and exits anyway.
//!
//! The exit code is part of the contract: 0 for any completed graceful
//! shutdown (signals included — a supervisor's `stop` succeeding is the
//! normal outcome), 1 for fatal startup errors and forced exits.
use crate::composition::bootstrap;
use crate::daemon::shutdown::{DrainProbe, ShutdownGate, ShutdownReason, SignalGuard, TaskBook};
use crate::hosting::registry::{HostParams, ThreadRegistry};
use crate::transport::serve::{ServeExpose, ServeOptions, StartupParts, start_with_listeners};
use nuo_host::lock::ProcessLock;
use nuo_persistence::config::Config;
use nuo_protocol::{AgentDefinition, AgentIdentity};
use nuo_wire_server::serve_discovery as discovery;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Supervisor notification callback (e.g. systemd `NOTIFY_SOCKET`).
pub type NotifyCallback = Box<dyn Fn(&str) + Send + Sync>;

pub struct HostOptions {
    pub port: u16,
    pub expose: ServeExpose,
    pub token: Option<String>,
    /// Require a bearer token on the loopback TCP listener;
    /// resolved by the CLI from `[server] local_auth` + `--no-local-auth`.
    pub local_auth: bool,
    /// Fall back to an OS-assigned port when the requested one is taken:
    /// on for the CLI default port, off for an explicit `--port`
    /// (a stated bind must fail loudly, not silently move).
    pub port_fallback: bool,
    /// Serve the control plane over the native per-user local IPC transport.
    pub local_endpoint: Option<nuo_host::ipc::LocalEndpoint>,
    /// [INV-SERVER-03] Zero TCP on Client-Bound Posture:
    /// Pure UDS/Local IPC mode — no TCP socket listener spawned.
    pub disable_tcp: bool,
}

pub struct HostIdentity {
    pub identity: AgentIdentity,
    pub preset: AgentDefinition,
}

/// The server lifecycle configuration, resolved once at startup.
/// Mirrors `[server]` in `config.toml` (see `ServerConfig`) with the
/// always-on escape hatch surfaced as `idle_exit: None`.
#[derive(Debug, Clone)]
pub struct LifecycleOptions {
    /// Total budget for the graceful drain before the force path.
    pub shutdown_grace: Duration,
    /// Auto-exit after this much continuous zero-sessions-zero-clients time.
    /// `None` = never (always-on deployments).
    pub idle_exit: Option<Duration>,
    /// Test seam (never set in production): park the drain after it is
    /// announced so a test can land an escalation at a deterministic point.
    #[doc(hidden)]
    pub drain_probe: Option<Arc<DrainProbe>>,
}

impl LifecycleOptions {
    pub fn from_config() -> Self {
        let cfg = Config::load().server;
        Self {
            shutdown_grace: Duration::from_secs(cfg.shutdown_grace_secs.max(1)),
            idle_exit: match cfg.idle_exit_minutes {
                0 => None,
                minutes => Some(Duration::from_secs(minutes * 60)),
            },
            drain_probe: None,
        }
    }
}

impl Default for LifecycleOptions {
    fn default() -> Self {
        Self {
            shutdown_grace: Duration::from_secs(10),
            idle_exit: Some(Duration::from_secs(5 * 60)),
            drain_probe: None,
        }
    }
}

/// What ended the server: surfaced to the binary for its exit line/code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunOutcome {
    /// The graceful drain completed within its budget.
    Stopped { reason: ShutdownReason },
    /// The grace budget expired (or a second trigger escalated); stragglers
    /// were aborted. Exit code is still 0 for a signal-initiated stop — the
    /// server *did* stop, the hooks that did not finish are named in the log.
    ForcedExit { reason: ShutdownReason },
    /// Startup could not complete (bind failure, single-instance lock
    /// contended past its wait). Exit code 1.
    StartupFailed(String),
}

impl RunOutcome {
    pub fn exit_code(&self) -> i32 {
        match self {
            Self::Stopped { .. } | Self::ForcedExit { .. } => 0,
            Self::StartupFailed(_) => 1,
        }
    }

    pub fn reason(&self) -> String {
        match self {
            Self::Stopped { reason } | Self::ForcedExit { reason } => reason.to_string(),
            Self::StartupFailed(what) => format!("startup failed: {what}"),
        }
    }
}

/// Run the server until a shutdown trigger, then drain within the configured
/// grace budget. Installs the OS signal listeners itself. See the module
/// docs for the phase-by-phase breakdown.
pub async fn run(
    identity: HostIdentity,
    opts: HostOptions,
) -> Result<(), Box<dyn std::error::Error>> {
    let outcome = run_with_outcome(identity, opts).await;
    if let RunOutcome::StartupFailed(what) = &outcome {
        return Err(what.clone().into());
    }
    Ok(())
}

/// The lifecycle state machine. Exposed for the binaries, which
/// map [`RunOutcome`] onto exit codes and final log lines.
pub async fn run_with_outcome(identity: HostIdentity, opts: HostOptions) -> RunOutcome {
    run_with_gate(
        identity,
        opts,
        Arc::new(ShutdownGate::new()),
        LifecycleOptions::from_config(),
    )
    .await
}

/// Run bounded local server initialization stages (`Storage` → `Runtime` →
/// `Ready`) after listeners and discovery are live ( `[INV-SRVPHASE-01]`,
/// `[INV-SRVPHASE-06]`).
async fn run_server_init_stages(
    registry: &Arc<ThreadRegistry>,
    cancel: &tokio_util::sync::CancellationToken,
    needs_init: bool,
) -> Result<nuo_persistence::db::PersistenceHandle, String> {
    if !needs_init {
        registry.start_server_task_monitor();
        registry.start_persistence_health_monitor();
        registry.spawn_idle_reaper(cancel.clone());
        super::storage::start_maintenance(registry.storage.database()?.clone(), cancel.clone());
        return Ok(registry.storage.database()?.clone());
    }
    registry.set_server_phase(nuo_protocol::ServerPhase::initializing_with(
        nuo_protocol::ServerInitStage::Storage,
        None,
        Some(crate::daemon::shutdown::unix_now_ms()),
    ));
    if let Err(error) = super::storage::initialize_storage(registry).await {
        registry.set_server_phase(nuo_protocol::ServerPhase::Failed {
            code: Some("storage_init_failed".to_string()),
            message: error.clone(),
        });
        nuo_host::diagnostics::record_event("server", "startup_failed", &error, None);
        eprintln!("nuo: server storage initialization failed: {error}");
        return Err(error);
    }
    registry.set_server_phase(nuo_protocol::ServerPhase::initializing_with(
        nuo_protocol::ServerInitStage::Runtime,
        None,
        Some(crate::daemon::shutdown::unix_now_ms()),
    ));
    if let Err(error) = super::storage::initialize_runtime(registry).await {
        registry.set_server_phase(nuo_protocol::ServerPhase::Failed {
            code: Some("runtime_init_failed".to_string()),
            message: error.clone(),
        });
        nuo_host::diagnostics::record_event("server", "startup_failed", &error, None);
        eprintln!("nuo: server runtime initialization failed: {error}");
        return Err(error);
    }
    registry.spawn_idle_reaper(cancel.clone());
    super::storage::start_maintenance(registry.storage.database()?.clone(), cancel.clone());
    registry.set_server_phase(nuo_protocol::ServerPhase::Ready);
    Ok(registry.storage.database()?.clone())
}

/// The testable core: `gate` is the shutdown trigger source (the production
/// caller installs OS signals into it; tests request reasons directly) and
/// `lifecycle` carries the budgets. See [`run_with_outcome`].
pub async fn run_with_gate(
    identity: HostIdentity,
    opts: HostOptions,
    gate: Arc<ShutdownGate>,
    lifecycle: LifecycleOptions,
) -> RunOutcome {
    run_inner(identity, opts, gate, lifecycle, None, Default::default()).await
}

/// [`run_with_gate`] with an externally supplied registry: integration tests
/// host hand-built sessions (no assembly) and observe the drain through the
/// same registry the run loop drives. Production always builds its own
/// ([`crate::hosting::registry::ThreadRegistry::prehost_only`]) via [`run_with_gate`].
pub async fn run_with_registry(
    identity: HostIdentity,
    opts: HostOptions,
    gate: Arc<ShutdownGate>,
    lifecycle: LifecycleOptions,
    registry: Arc<ThreadRegistry>,
) -> RunOutcome {
    run_inner(
        identity,
        opts,
        gate,
        lifecycle,
        Some(registry),
        Default::default(),
    )
    .await
}

#[derive(Default)]
pub struct Supervisor {
    pub listeners: crate::transport::serve::Listeners,
    pub notify: Option<NotifyCallback>,
}
pub async fn run_supervised(
    identity: HostIdentity,
    opts: HostOptions,
    gate: Arc<ShutdownGate>,
    lifecycle: LifecycleOptions,
    supervisor: Supervisor,
) -> RunOutcome {
    run_inner(identity, opts, gate, lifecycle, None, supervisor).await
}
async fn run_inner(
    identity: HostIdentity,
    opts: HostOptions,
    gate: Arc<ShutdownGate>,
    lifecycle: LifecycleOptions,
    registry: Option<Arc<ThreadRegistry>>,
    supervisor: Supervisor,
) -> RunOutcome {
    let HostIdentity { identity, preset } = identity;
    let _signals = SignalGuard::install(gate.clone());
    // Server-wide panic visibility (task supervision): a detached server has
    // no controlling terminal, so a panicking task's default-hook output
    // went nowhere. Log every panic (with origin) through tracing first;
    // supervised call sites then turn it into a state transition instead of
    // a silent zombie. Installed before any task is spawned.
    crate::daemon::task_fault_tolerance::install_panic_hook();
    let gate: Arc<ShutdownGate> = Arc::new(
        (*gate)
            .clone()
            .with_version(crate::transport::serve::server_version()),
    );
    bootstrap::ensure_app_roots();

    // Acquire ownership before opening the database or binding endpoints.
    // The OS releases this lock when its owner exits, including after a crash.
    let instance_lock = match ProcessLock::acquire(&discovery::global_lock_path()) {
        Ok(lock) => lock,
        Err(error) => return RunOutcome::StartupFailed(error),
    };

    let (registry, needs_init) = match registry {
        Some(existing) => {
            let needs_init = matches!(
                existing.server_phase(),
                nuo_protocol::ServerPhase::Initializing { .. }
            );
            (existing, needs_init)
        }
        None => (
            Arc::new(ThreadRegistry::new_initializing(HostParams {
                identity,
                preset,
            })),
            true,
        ),
    };
    let started_at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    registry.set_monitor_meta(String::new(), started_at).await;

    let notify = |message: &str| {
        if let Some(f) = &supervisor.notify {
            f(message)
        }
    };
    notify("STATUS=Initializing Nuo");
    let mut handle = start_with_listeners(
        ServeOptions {
            port: opts.port,
            expose: opts.expose,
            token: opts.token,
            local_auth: opts.local_auth,
            port_fallback: opts.port_fallback,
            local_endpoint: opts.local_endpoint.clone(),
            disable_tcp: opts.disable_tcp,
            gate: Some(Arc::clone(&gate)),
        },
        Arc::clone(&registry),
        supervisor.listeners,
    );
    // Destructure the startup receivers into locals: awaiting through the
    // struct would partially move `handle`, which the drain phases still
    // need (conns / tasks / cancel).
    let StartupParts { port_rx, local_rx } = handle.startup.take();
    let port = match port_rx.await {
        Ok(Ok(port)) => port,
        Ok(Err(error)) => {
            // Bind failed with the real io::Error — cancel the sibling
            // listener, then surface a readable fatal.
            handle.cancel.cancel();
            return RunOutcome::StartupFailed(error.to_string());
        }
        Err(_) => {
            handle.cancel.cancel();
            return RunOutcome::StartupFailed(
                "the TCP listener task exited before binding".to_string(),
            );
        }
    };
    let bound_local = match local_rx.await {
        Ok(Ok(endpoint)) => endpoint,
        Ok(Err(error)) => {
            handle.cancel.cancel();
            return RunOutcome::StartupFailed(format!("native local IPC bind failed: {error}"));
        }
        Err(_) => {
            handle.cancel.cancel();
            return RunOutcome::StartupFailed(
                "the native local IPC listener task exited before binding".to_string(),
            );
        }
    };

    let process_identity = match nuo_host::process::process_identity(std::process::id()) {
        Ok(identity) => identity,
        Err(error) => {
            handle.cancel.cancel();
            return RunOutcome::StartupFailed(format!(
                "could not establish server process identity: {error}"
            ));
        }
    };

    // Discovery record (0100): written immediately after both
    // configured transports bind — before storage/runtime initialization — so
    // connecting clients immediately observe `ServerPhase::Initializing` and
    // transition cleanly to `ServerPhase::Ready`.
    // The lease removes it on *every* exit path (Drop), including panics.
    //
    let record = discovery::Discovery {
        pid: std::process::id(),
        process_birth_token: Some(process_identity.birth_token),
        port,
        token: handle.token.clone(),
        started_at,
        local_endpoint: bound_local.clone(),
        version: crate::transport::serve::server_version().to_string(),
        protocol: nuo_protocol::PROTOCOL_VERSION,
        // Report the host's graceful shutdown budget for diagnostics.
        grace_secs: Some(lifecycle.shutdown_grace.as_secs()),
    };
    let discovery_path = match discovery::write_global(&record) {
        Ok(path) => path,
        Err(error) => {
            handle.cancel.cancel();
            return RunOutcome::StartupFailed(format!(
                "could not publish server discovery record: {error}"
            ));
        }
    };
    let mut discovery_lease = discovery::DiscoveryLease::new(
        Some(discovery_path),
        record.pid,
        record.process_birth_token,
    );

    // Bounded local initialization stages ( `[INV-SRVPHASE-01]`,
    // `[INV-SRVPHASE-06]`): listeners and discovery are already live,
    // so clients connected during startup observe `Storage (with migration
    // progress if applicable) -> Runtime -> Ready` rather than blind polling.
    let database = match run_server_init_stages(&registry, &handle.cancel, needs_init).await {
        Ok(db) => db,
        Err(error) => {
            discovery_lease.release();
            handle.cancel.cancel();
            // Let connected clients flush `ServerPhaseChanged(Failed)` cleanly
            // (zero wait when 0 clients are connected; bounded at 250 ms).
            handle
                .conns
                .wait_empty_or_cancel(Duration::from_millis(250))
                .await;
            return RunOutcome::StartupFailed(error);
        }
    };

    notify("READY=1");
    // Whole-server derived projection catch-up:
    // runs asynchronously after `Ready` rather than hijacking the first
    // thread's `assemble_with_store`. Single-thread opens during catch-up
    // self-heal on demand via `catch_up_single_session`.
    if needs_init {
        let handle = database.clone();
        tokio::spawn(async move {
            super::storage::catch_up_projections(handle).await;
        });
    }

    // Foreground banner: where the server listens and how to reach it, on
    // stderr so piping stays clean.
    let bind = if opts.expose == crate::transport::serve::ServeExpose::Public {
        "0.0.0.0"
    } else {
        "127.0.0.1"
    };
    if let Some(endpoint) = &bound_local {
        eprintln!("nuo: local control plane on {endpoint}");
    }
    if port > 0 {
        eprintln!("nuo: serving sessions on ws://{bind}:{port}");
        eprintln!("nuo: health probe on http://{bind}:{port}/healthz");
    }
    eprintln!("nuo: observe with `nuo status --watch`, connect with `nuo -t [id]`");
    if handle.token.is_some() {
        // Never print the token itself: it is a credential and stderr lands
        // in scrollback, logs, and terminal sharing. The discovery record
        // carries it, written owner-only (0600) — point the operator there.
        let scope = if opts.expose == crate::transport::serve::ServeExpose::Public {
            "exposed listener"
        } else {
            "listener (local_auth)"
        };
        match discovery::global_discovery_path().exists() {
            true => eprintln!(
                "nuo: {scope} requires a bearer token; read it from the discovery file {}",
                discovery::global_discovery_path().display()
            ),
            false => eprintln!(
                "nuo: {scope} requires a bearer token, but the discovery file could not be written — check the logs"
            ),
        }
    }
    tracing::info!(%bind, port, "nuo server: listening");
    nuo_host::diagnostics::record_event(
        "server",
        "started",
        &format!("server listening on bind={bind} port={port}"),
        None,
    );

    // Boot rehost: every service task in the durable task ledger
    // that carries a restart policy is re-spawned on the **registry's
    // server-task fabric** — so its lifecycle events are monitor-visible,
    // not lost to an unobserved manager. Failures are logged
    // and non-fatal.
    {
        for (job_id, command) in super::service_restart::candidates(database.clone()).await {
            let registry = Arc::clone(&registry);
            tokio::spawn(async move {
                match registry
                    .spawn_server_task(
                        command,
                        Some(format!("rehost:{job_id}")),
                        nuo_protocol::JobKind::Service,
                    )
                    .await
                {
                    Ok(info) => {
                        tracing::info!(job = %info.id.0, "rehosted service started");
                    }
                    Err(error) => {
                        tracing::warn!(%error, "rehosted service failed to start");
                    }
                }
            });
        }
    }

    // The process lock fences recovery. Start only after storage and runtime
    // are ready and stop admitting work at the first shutdown signal.
    handle.tasks.track(
        "schedules",
        super::schedules::start(registry.clone(), database.clone(), gate.cancelled()),
    );
    handle
        .tasks
        .track("media", registry.media.start(gate.cancelled()));

    // Serving
    // Wait for a trigger, or the idle-exit timer.
    serve_until_trigger(&gate, &registry, &handle, lifecycle.idle_exit).await;

    notify("STOPPING=1");
    // Draining: budgeted phases, each checking `forced`
    let reason = gate
        .reason()
        .unwrap_or(ShutdownReason::Fatal("unknown".into()));
    tracing::info!(%reason, remaining_budget =? lifecycle.shutdown_grace, "nuo server: draining");
    let deadline = tokio::time::Instant::now() + lifecycle.shutdown_grace;

    // Test seam: park here so a test can land an escalation (or observe the
    // budget) before the graceful phases run. Never installed in production.
    if let Some(probe) = &lifecycle.drain_probe {
        probe.wait_released().await;
    }

    // Phase 1 — pull the advertisement *first*: a client reading the record
    // right now must not discover a server that is going away.
    discovery_lease.release();

    // Phase 2 — stop accepting, close live connections, confirm the loops.
    handle.cancel.cancel();
    registry.set_server_phase(nuo_protocol::ServerPhase::Draining {
        reason: Some(reason.to_string()),
    });
    registry
        .broadcast_all_sessions(nuo_protocol::AgentResponse::Exit)
        .await;
    if !gate.forced() {
        handle.conns.drain().await;
    }
    let tasks: Arc<TaskBook> = handle.tasks.clone();
    if !gate.forced() {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let hung = tasks.join_all_with_budget(remaining).await;
        for (name, why) in &hung {
            tracing::warn!(task = %name, %why, "nuo server: task did not stop within the grace budget");
        }
    }

    // Phase 3 — tear every session down concurrently, each hook bounded by
    // the *remaining* budget (a slow listener drain must not eat the
    // sessions' share).
    let hook_budget = deadline.saturating_duration_since(tokio::time::Instant::now());
    let hook_budget = hook_budget
        .min(Duration::from_secs(5))
        .max(Duration::from_millis(50));
    if !gate.forced() {
        registry
            .shutdown_all_sessions_with_hook_budget(hook_budget)
            .await;
    }

    // Force path (budget exhausted or second trigger): abort stragglers; the
    // RAII leases below still run. `reason` already latched the *original*
    // trigger; the outcome distinguishes only how the drain ended.
    let forced = gate.forced() || tokio::time::Instant::now() > deadline;
    if forced {
        tasks.abort_all();
    }
    if !forced {
        let flush = tokio::task::spawn_blocking(move || {
            nuo_persistence::connection_usage::ConnectionUsage::flush_if_dirty(&database)
        });
        match tokio::time::timeout_at(deadline, flush).await {
            Ok(Ok(Ok(()))) => {}
            Ok(Ok(Err(error))) => tracing::warn!(%error,"usage flush failed"),
            Ok(Err(error)) => tracing::warn!(%error,"usage flush task failed"),
            Err(_) => tracing::warn!("shutdown budget exhausted flushing usage"),
        }
    }
    drop(instance_lock);

    nuo_host::diagnostics::record_event(
        "server",
        "exiting",
        &format!("server stopped ({reason})"),
        None,
    );

    if forced {
        tracing::warn!(
            %reason,
            "nuo server: forced exit — some teardown work was abandoned (see the task warnings above)"
        );
        RunOutcome::ForcedExit { reason }
    } else {
        RunOutcome::Stopped { reason }
    }
}

/// The serving steady-state: wait for the first trigger. When `idle_exit`
/// is armed, also watch for "zero sessions + zero connections held for the
/// whole grace period" and request the IdleTimeout trigger.
/// Under [INV-SERVER-07], server integrity is persistent and does NOT
/// prematurely self-terminate simply because client viewports disconnect.
async fn serve_until_trigger(
    gate: &Arc<ShutdownGate>,
    registry: &Arc<ThreadRegistry>,
    handle: &crate::transport::serve::ServeHandle,
    idle_exit: Option<Duration>,
) {
    let triggered = gate.triggered();
    tokio::pin!(triggered);
    let idle: std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> = match idle_exit {
        Some(grace) => idle_exit_future(registry, handle, grace),
        None => Box::pin(std::future::pending::<()>()),
    };
    tokio::pin!(idle);
    tokio::select! {
        _ = &mut triggered => {}
        _ = &mut idle => {
            gate.request(ShutdownReason::IdleTimeout, false);
        }
    }
}

/// Resolves after `grace` with no sessions, connections or media work.
/// Resets its timer on any activity, so spawn/exit flapping between
/// back-to-back invocations never trips it.
fn idle_exit_future(
    registry: &Arc<ThreadRegistry>,
    handle: &crate::transport::serve::ServeHandle,
    grace: Duration,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
    let registry = registry.clone();
    let conns = handle.conns.clone();
    Box::pin(async move {
        let mut idle_since: Option<tokio::time::Instant> = None;
        loop {
            tokio::time::sleep(Duration::from_secs(5)).await;
            let empty = registry.session_count().await == 0
                && conns.is_empty()
                && !registry.media.has_work();
            if empty {
                let since = *idle_since.get_or_insert_with(tokio::time::Instant::now);
                if since.elapsed() >= grace {
                    return;
                }
            } else {
                idle_since = None;
            }
        }
    })
}
