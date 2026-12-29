//! End-to-end server spawn coverage.
//!
//! The CLI binary comes from [`crate::support::binary_path`], which resolves
//! the path built by the nextest setup script (`NUO_TEST_BIN`) or a
//! freshness-verified sibling binary. The server binary comes from
//! `NUO_TEST_SERVER_BIN` or a sibling `nuo-server`.
#![cfg(unix)]
#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use nuo_persistence::thread::ThreadSession;
use nuo_server::hosting::registry::{HostedThread, ThreadRegistry};
use nuo_sessions::monitor::MonitorTracker;
use tokio::sync::{Mutex, broadcast, mpsc};

/// The binary under test. Fails the calling test (never silently skips) when no
/// fresh binary exists: an E2E tier that quietly does nothing is not a tier.
fn nuo_binary() -> PathBuf {
    crate::support::binary_path().expect("resolve a fresh `nuo` binary for E2E")
}

fn discovery_path(root: &Path) -> PathBuf {
    root.join("nuo-server").join("instance").join("server.json")
}

/// Inheritance invariant plus detachment invariant:
/// a standalone server carrying `NUO_HOME` starts this exact build in a
/// fresh Unix session and keeps every server artifact inside the sandbox.
#[tokio::test]
async fn spawned_server_inherits_the_nuo_home_sandbox() {
    // Process-wide facts below:
    let _serial = crate::support::serial();
    let own = tempfile::tempdir().unwrap();
    let own_root = own.path().to_path_buf();
    let mut command = Command::new(super::server_binary());
    command.args(["--port", "0"]);
    command
        .env("NUO_HOME", &own_root)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .current_dir("/");
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: `setsid` is async-signal-safe and detaches the spawned child
        // into its own session and process group.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    let child = command.spawn().expect("spawn the sandboxed server");
    let server_pid = child.id();

    let cleanup = crate::support::ChildGuard::new(child);
    let own_record = discovery_path(&own_root);
    let deadline = Instant::now() + Duration::from_secs(15);
    let record = loop {
        if let Ok(bytes) = std::fs::read(&own_record)
            && let Ok(record) =
                serde_json::from_slice::<nuo_wire_server::serve_discovery::Discovery>(&bytes)
        {
            break record;
        }
        assert!(
            Instant::now() < deadline,
            "server never advertised inside its sandbox"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    };

    assert_eq!(record.pid, server_pid, "sandbox record must name the child");
    assert_eq!(
        record.version,
        env!("CARGO_PKG_VERSION"),
        "Cargo must execute the freshly-built server, never a stale target artifact"
    );

    // `setsid(2)` makes the server both session and process-group leader.
    // SAFETY: `server_pid` names the live child owned by this test.
    assert_eq!(
        unsafe { libc::getsid(server_pid as libc::pid_t) },
        server_pid as libc::pid_t
    );
    // SAFETY: `server_pid` names the live child owned by this test.
    assert_eq!(
        unsafe { libc::getpgid(server_pid as libc::pid_t) },
        server_pid as libc::pid_t
    );

    super::stop(cleanup);
    assert!(!own_record.exists(), "drained server must remove discovery");
}

async fn host_idle_thread(registry: &ThreadRegistry, project: &Path) -> String {
    let session = Arc::new(ThreadSession::for_workspace(
        nuo_persistence::db::PersistenceHandle::open(&nuo_host::paths::get(), None).unwrap(),
        Some(nuo_protocol::WorkspaceBinding::new(project)),
        nuo_plugin_host::roles::resolve_role_manifest(Some("developer")),
    ));
    host_thread(registry, session, project, "developer").await
}

async fn host_thread(
    registry: &ThreadRegistry,
    session: Arc<ThreadSession>,
    project: &Path,
    role: &str,
) -> String {
    let id = session.id().await;
    let (req_tx, _req_rx) = mpsc::channel::<nuo_protocol::AgentRequest>(64);
    let (events, _) = broadcast::channel::<nuo_protocol::AgentResponse>(16);
    let mut base = nuo_protocol::MonitoredThread::empty(id.clone());
    base.project_root = project.display().to_string();
    base.role = role.to_string();
    let tracker = Arc::new(Mutex::new(MonitorTracker::bootstrap(
        base,
        nuo_protocol::ThreadActivity::Idle,
    )));
    registry
        .host(HostedThread {
            spawn: None,
            workspace_root: Some(project.to_path_buf()),
            human_channel: Default::default(),
            security: Arc::new(
                nuo_server::security::workspace::WorkspaceSecurityStore::for_handle(
                    session.persistence().clone(),
                ),
            ),
            session,
            shared_confinement: nuo_protocol::SharedConfinement::default(),
            req_tx,
            events,
            cancel: tokio_util::sync::CancellationToken::new(),
            driver_done: std::sync::Arc::new(tokio::sync::Semaphore::new(1)),
            tracker,
            sync_buffer: Arc::new(Mutex::new(nuo_sessions::AttachSyncBuffer::new())),
            command_catalog: nuo_protocol::CommandCatalog::default(),
            initial_provider: "test-provider".into(),
            initial_model: "test-model".into(),
            initial_effort: None,
            initial_thinking: None,
            created_at: Instant::now(),
            agent_for_session_end: None,
        })
        .await;
    id
}

async fn run_cli(cli: &Path, home: &Path, cwd: &Path, args: &[&str], stdin: Stdio) -> Output {
    tokio::process::Command::new(cli)
        .args(args)
        .env("NUO_HOME", home)
        .current_dir(cwd)
        .stdin(stdin)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .await
        .expect("run the nuo CLI")
}

/// `thread rm --all` is a client-side orchestration over the existing
/// kill contract. Driven through the real binary, it must enumerate a live
/// server's snapshot, refuse without affirmative consent, then kill every row.
#[tokio::test]
async fn thread_rm_all_purges_every_hosted_thread_through_the_cli() {
    // Process-wide facts below:
    let _serial = crate::support::serial();
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let _paths = nuo_host::paths::TestDirsGuard::install(nuo_host::paths::Dirs {
        config_dir: home.join("nuo-server/config"),
        state_dir: home.join("nuo-server/state"),
        data_dir: home.join("nuo-server/data"),
        cache_dir: home.join("nuo-server/cache"),
        runtime_dir: Some(home.join("nuo-server/instance")),
    });
    let project = tmp.path().join("project");
    std::fs::create_dir_all(&project).unwrap();

    let registry = Arc::new(ThreadRegistry::prehost_only(
        nuo_persistence::db::PersistenceHandle::open(&nuo_host::paths::get(), None).unwrap(),
    ));
    for _ in 0..3 {
        host_idle_thread(&registry, &project).await;
    }
    assert_eq!(registry.session_count().await, 3);

    let mut handle = nuo_server::transport::serve::start_server(
        nuo_server::transport::serve::ServeOptions::default(),
        registry.clone(),
    );
    let port = handle.startup.port.take().unwrap().await.unwrap().unwrap();
    let _ = handle;

    // Publish the record the client discovers. The pid is this test process:
    // it is the process actually serving `port` from the in-process server.
    let instance_dir = home.join("nuo-server").join("instance");
    std::fs::create_dir_all(&instance_dir).unwrap();
    let record = nuo_wire_server::serve_discovery::Discovery {
        pid: std::process::id(),
        port,
        token: None,
        started_at: 0,
        version: nuo_server::transport::serve::server_version().to_string(),
        protocol: nuo_protocol::PROTOCOL_VERSION,
        ..Default::default()
    };
    std::fs::write(
        instance_dir.join("server.json"),
        serde_json::to_vec(&record).unwrap(),
    )
    .unwrap();

    let cli = nuo_binary();

    // Destructive bulk action defaults to "no": an unattended stdin removes nothing.
    let output = run_cli(
        &cli,
        &home,
        &project,
        &["thread", "rm", "--all"],
        Stdio::null(),
    )
    .await;
    assert!(output.status.success(), "abort must exit cleanly");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("aborting purge"),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(registry.session_count().await, 3);

    // `--force` is the explicit affirmative: every snapshot row is killed.
    let output = run_cli(
        &cli,
        &home,
        &project,
        &["thread", "rm", "--all", "--force"],
        Stdio::null(),
    )
    .await;
    assert!(
        output.status.success(),
        "purge failed: {} (stderr: {})",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("Removed 3 thread(s)"),
        "stdout: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert_eq!(registry.session_count().await, 0);
    let snapshot = registry
        .monitor_snapshot(nuo_protocol::MonitorAction {
            watch: false,
            include_idle: true,
        })
        .await;
    assert!(snapshot.threads.is_empty(), "thread table must be emptied");

    // Purging an already-empty server is a clean no-op, not an error.
    let output = run_cli(
        &cli,
        &home,
        &project,
        &["thread", "rm", "--all", "--force"],
        Stdio::null(),
    )
    .await;
    assert!(output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("no thread history to remove"),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// /0254: `ls` and `rm --all` support orthogonal `--role` filtering and
/// `rm` deletes durable history, not just the resident driver.
#[tokio::test]
async fn thread_ls_and_rm_are_role_scoped_and_durable() {
    // Process-wide facts below:
    let _serial = crate::support::serial();
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let _paths = nuo_host::paths::TestDirsGuard::install(nuo_host::paths::Dirs {
        config_dir: home.join("nuo-server/config"),
        state_dir: home.join("nuo-server/state"),
        data_dir: home.join("nuo-server/data"),
        cache_dir: home.join("nuo-server/cache"),
        runtime_dir: Some(home.join("nuo-server/instance")),
    });
    let project = tmp.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    // The plugin id must not collide with a built-in role id or a /role
    // subcommand; `AgentDefinitionManifest::validate` rejects reserved ids.
    let reviewer_role_dir = home
        .join("nuo-server")
        .join("config")
        .join("roles")
        .join("code-reviewer");
    std::fs::create_dir_all(&reviewer_role_dir).unwrap();
    std::fs::write(
        reviewer_role_dir.join("role.toml"),
        "schema_version = 5\nid = \"code-reviewer\"\nname = \"Code Reviewer\"\n",
    )
    .unwrap();

    let dev_store = ThreadSession::for_workspace(
        nuo_persistence::db::PersistenceHandle::open(&nuo_host::paths::get(), None).unwrap(),
        Some(nuo_protocol::WorkspaceBinding::new(&project)),
        nuo_plugin_host::roles::resolve_role_manifest(Some("developer")),
    );
    let dev_id = dev_store.id().await;
    dev_store
        .replace_messages(vec![nuo_protocol::Message::new(
            nuo_protocol::Role::User,
            "developer history",
        )])
        .await
        .unwrap();

    let reviewer_store = ThreadSession::for_workspace(
        nuo_persistence::db::PersistenceHandle::open(&nuo_host::paths::get(), None).unwrap(),
        Some(nuo_protocol::WorkspaceBinding::new(&project)),
        nuo_plugin_host::roles::resolve_role_manifest(Some("code-reviewer")),
    );
    let reviewer_id = reviewer_store.id().await;
    reviewer_store
        .replace_messages(vec![nuo_protocol::Message::new(
            nuo_protocol::Role::User,
            "reviewer history",
        )])
        .await
        .unwrap();

    let registry = Arc::new(ThreadRegistry::prehost_only(
        nuo_persistence::db::PersistenceHandle::open(&nuo_host::paths::get(), None).unwrap(),
    ));
    let mut handle = nuo_server::transport::serve::start_server(
        nuo_server::transport::serve::ServeOptions::default(),
        registry,
    );
    let port = handle.startup.port.take().unwrap().await.unwrap().unwrap();
    let _ = handle;

    let instance_dir = home.join("nuo-server").join("instance");
    std::fs::create_dir_all(&instance_dir).unwrap();
    let record = nuo_wire_server::serve_discovery::Discovery {
        pid: std::process::id(),
        port,
        token: None,
        started_at: 0,
        version: nuo_server::transport::serve::server_version().to_string(),
        protocol: nuo_protocol::PROTOCOL_VERSION,
        ..Default::default()
    };
    std::fs::write(
        instance_dir.join("server.json"),
        serde_json::to_vec(&record).unwrap(),
    )
    .unwrap();

    let cli = nuo_binary();

    // Filtering by `--role developer` returns only the developer thread.
    let output = run_cli(
        &cli,
        &home,
        &project,
        &["thread", "ls", "--role", "developer", "--json"],
        Stdio::null(),
    )
    .await;
    assert!(output.status.success());
    let rows: Vec<nuo_protocol::MonitoredThread> = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(rows.len(), 1, "rows: {rows:?}");
    assert_eq!(rows[0].id, dev_id);
    assert_eq!(rows[0].role, "developer");

    // Unfiltered `thread ls` shows all threads across roles.
    let output = run_cli(
        &cli,
        &home,
        &project,
        &["thread", "ls", "--json"],
        Stdio::null(),
    )
    .await;
    assert!(output.status.success());
    let all_roles: Vec<nuo_protocol::MonitoredThread> =
        serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(all_roles.len(), 2, "rows: {all_roles:?}");

    // Developer purge must not touch the reviewer thread in the same workspace.
    let output = run_cli(
        &cli,
        &home,
        &project,
        &["thread", "rm", "--all", "--role", "developer", "--force"],
        Stdio::null(),
    )
    .await;
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let handle =
        nuo_persistence::db::PersistenceHandle::for_instance(&nuo_host::paths::get(), None);
    let reader = handle.reader().unwrap();
    assert!(
        reader.get_session(&dev_id).unwrap().is_none(),
        "developer thread must be durably deleted"
    );
    assert!(
        reader.get_session(&reviewer_id).unwrap().is_some(),
        "reviewer thread must survive a developer-scoped purge"
    );
    drop(reader);

    // An explicit `--role code-reviewer` selects the other scope.
    let output = run_cli(
        &cli,
        &home,
        &project,
        &[
            "thread",
            "rm",
            "--all",
            "--role",
            "code-reviewer",
            "--force",
        ],
        Stdio::null(),
    )
    .await;
    assert!(output.status.success());
    let reader = handle.reader().unwrap();
    assert!(
        reader.get_session(&reviewer_id).unwrap().is_none(),
        "reviewer thread must be deleted in its own scope"
    );
}

/// `stop` is runtime-only; `rm` is the durable delete. The same
/// thread survives the first and disappears after the second.
#[tokio::test]
async fn thread_stop_keeps_history_but_rm_deletes_it() {
    // Process-wide facts below:
    let _serial = crate::support::serial();
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let _paths = nuo_host::paths::TestDirsGuard::install(nuo_host::paths::Dirs {
        config_dir: home.join("nuo-server/config"),
        state_dir: home.join("nuo-server/state"),
        data_dir: home.join("nuo-server/data"),
        cache_dir: home.join("nuo-server/cache"),
        runtime_dir: Some(home.join("nuo-server/instance")),
    });
    let project = tmp.path().join("project");
    std::fs::create_dir_all(&project).unwrap();

    let store = Arc::new(ThreadSession::for_workspace(
        nuo_persistence::db::PersistenceHandle::open(&nuo_host::paths::get(), None).unwrap(),
        Some(nuo_protocol::WorkspaceBinding::new(&project)),
        nuo_plugin_host::roles::resolve_role_manifest(Some("developer")),
    ));
    store
        .replace_messages(vec![nuo_protocol::Message::new(
            nuo_protocol::Role::User,
            "keep me across stop",
        )])
        .await
        .unwrap();

    let registry = Arc::new(ThreadRegistry::prehost_only(
        nuo_persistence::db::PersistenceHandle::open(&nuo_host::paths::get(), None).unwrap(),
    ));
    let id = host_thread(&registry, store, &project, "developer").await;
    assert_eq!(registry.session_count().await, 1);

    let mut handle = nuo_server::transport::serve::start_server(
        nuo_server::transport::serve::ServeOptions::default(),
        registry.clone(),
    );
    let port = handle.startup.port.take().unwrap().await.unwrap().unwrap();
    let _ = handle;

    let instance_dir = home.join("nuo-server").join("instance");
    std::fs::create_dir_all(&instance_dir).unwrap();
    let record = nuo_wire_server::serve_discovery::Discovery {
        pid: std::process::id(),
        port,
        token: None,
        started_at: 0,
        version: nuo_server::transport::serve::server_version().to_string(),
        protocol: nuo_protocol::PROTOCOL_VERSION,
        ..Default::default()
    };
    std::fs::write(
        instance_dir.join("server.json"),
        serde_json::to_vec(&record).unwrap(),
    )
    .unwrap();

    let cli = nuo_binary();

    let output = run_cli(
        &cli,
        &home,
        &project,
        &["thread", "stop", "--all", "--force"],
        Stdio::null(),
    )
    .await;
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(registry.session_count().await, 0, "driver must be stopped");
    let reader =
        nuo_persistence::db::PersistenceHandle::for_instance(&nuo_host::paths::get(), None)
            .reader()
            .unwrap();
    assert!(
        reader.get_session(&id).unwrap().is_some(),
        "stop must retain durable history"
    );
    drop(reader);

    let output = run_cli(
        &cli,
        &home,
        &project,
        &["thread", "rm", "--all", "--force"],
        Stdio::null(),
    )
    .await;
    assert!(output.status.success());
    let reader =
        nuo_persistence::db::PersistenceHandle::for_instance(&nuo_host::paths::get(), None)
            .reader()
            .unwrap();
    assert!(
        reader.get_session(&id).unwrap().is_none(),
        "rm must delete durable history"
    );
}

/// `[INV-SRVPHASE-06]`: booting the real `nuo-server`
/// binary against a tampered-checksum `nuo.db` MUST fail fast with non-zero
/// exit, report the storage failure on stderr, and never leave a live
/// discovery record claiming readiness.
#[tokio::test]
async fn real_server_fails_fast_on_tampered_database_checksum() {
    // Process-wide facts below:
    let _serial = crate::support::serial();
    let own = tempfile::tempdir().unwrap();
    let own_root = own.path().to_path_buf();
    let db_path = own_root.join("nuo-server").join("data").join("nuo.db");
    std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();
    nuo_persistence::db::migrations::test_fixtures::create_nuo_db_at_version(&db_path, 1, None)
        .unwrap();
    nuo_persistence::db::migrations::test_fixtures::tamper_migration_checksum(
        &db_path,
        1,
        "bad-checksum",
    )
    .unwrap();

    let output = Command::new(super::server_binary())
        .args(["--port", "0"])
        .env("NUO_HOME", &own_root)
        .env("NUO_PORT", "0")
        .stdin(Stdio::null())
        .output()
        .expect("spawn nuo-server");

    assert!(
        !output.status.success(),
        "tampered DB must fail fast with non-zero exit"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("checksum mismatch"),
        "stderr must carry the checksum error, got:\n{stderr}"
    );
    assert!(
        !discovery_path(&own_root).exists(),
        "failed startup must release its discovery record"
    );
}

/// `[INV-SRVPHASE-06]`, `[INV-SRVPHASE-07]`: booting the
/// real `nuo-server` binary against a historical v1 `nuo.db`
/// snapshots `.pre-v2.*.bak`, runs all pending migrations to
/// `CURRENT_DB_VERSION`, reaches `ServerPhase::Ready`, and stops cleanly.
#[tokio::test]
async fn real_server_migrates_v1_database_with_backup_and_reaches_ready() {
    // Process-wide facts below:
    let _serial = crate::support::serial();
    let own = tempfile::tempdir().unwrap();
    let own_root = own.path().to_path_buf();
    let db_path = own_root.join("nuo-server").join("data").join("nuo.db");
    std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();
    nuo_persistence::db::migrations::test_fixtures::create_nuo_db_at_version(&db_path, 1, None)
        .unwrap();

    let cli = nuo_binary();
    let mut command = Command::new(super::server_binary());
    command.args(["--port", "0"]);
    command
        .env("NUO_HOME", &own_root)
        .env("NUO_PORT", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    nuo_host::process::configure_server_std(&mut command);

    let cleanup = crate::support::ChildGuard::new(command.spawn().unwrap());
    // Wait for discovery record to appear, then query `nuo status --json`
    // (which connects via Hello -> ServerHello) until the server is Ready.
    let disc = discovery_path(&own_root);
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut saw_ready = false;
    while Instant::now() < deadline {
        if disc.exists() {
            let status = Command::new(&cli)
                .args(["status", "--json"])
                .env("NUO_HOME", &own_root)
                .stdin(Stdio::null())
                .output()
                .expect("run nuo status --json");
            if status.status.success() {
                let stdout = String::from_utf8_lossy(&status.stdout);
                if stdout.contains(r#""phase":"ready""#) {
                    saw_ready = true;
                    break;
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        saw_ready,
        "server must finish migrating v1 DB and reach Ready"
    );

    // Mandatory pre-migration backup must exist beside nuo.db.
    let backups =
        nuo_persistence::db::migrations::test_fixtures::find_pre_migration_backups(&db_path, 2)
            .unwrap();
    assert!(
        !backups.is_empty(),
        "expected pre-v2 VACUUM INTO backup beside {}",
        db_path.display()
    );

    super::stop(cleanup);
}
