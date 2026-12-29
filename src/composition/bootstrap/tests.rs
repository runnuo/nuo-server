use super::*;
use std::time::Duration;
use tempfile::tempdir;

/// Own the **ambient paths** for the test's lifetime.
///
/// `assemble` resolves configuration through `nuo_host::paths::get()`, which is
/// process-global. A test that assembles a real session without installing a
/// sandbox therefore reads — and writes — whatever directory some *other*
/// concurrently running test happens to have installed. That is not a race in
/// the subject; it is a test wearing a process-wide fact without owning it
/// ( `[INV-TEST-10]`). [`nuo_host::paths::TestDirsGuard`] both claims the
/// process and installs the sandbox, so one call states both halves.
fn sandbox_paths() -> (tempfile::TempDir, nuo_host::paths::TestDirsGuard) {
    let dir = tempdir().expect("tempdir");
    let dirs = nuo_host::paths::Dirs {
        config_dir: dir.path().join("config"),
        data_dir: dir.path().join("data"),
        state_dir: dir.path().join("state"),
        cache_dir: dir.path().join("cache"),
        runtime_dir: None,
    };
    let guard = nuo_host::paths::TestDirsGuard::install(dirs);
    (dir, guard)
}

/// How long a *teardown* is allowed to take before it counts as a leak.
///
/// Generous on purpose. Teardown rides cancellation tokens and background
/// tasks, so the honest claim is "released without leaking", not "released
/// within a stopwatch reading that happens to hold on an idle machine"
///. Ten seconds still fails a genuine leak, and cannot be made to
/// fail by a loaded CI box.
const RELEASE_DEADLINE: Duration = Duration::from_secs(10);

/// The hub's refcount once it has stopped moving.
///
/// "Stopped moving" is two consecutive identical readings, which is the only
/// way to observe a value that asynchronous subscribers are still adding to.
/// Returns the last reading when the deadline passes, so a genuine leak still
/// fails the caller's assertion instead of hanging.
async fn settled_refs(hub: &nuo_host::FsWatcher) -> usize {
    let deadline = tokio::time::Instant::now() + RELEASE_DEADLINE;
    let mut previous = hub.total_ref_count();
    loop {
        if tokio::time::Instant::now() >= deadline {
            return previous;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
        let current = hub.total_ref_count();
        if current == previous {
            return current;
        }
        previous = current;
    }
}

/// Poll `probe` until it yields `Some`, or give up after `timeout`.
///
/// `async` on purpose: the thing being awaited is a *task* on this very runtime
/// (the reactive watcher's cancellation branch), and a blocking sleep would hold
/// the runtime thread that has to run it. A blocking wait here does not time out
/// slowly — it deadlocks the release it is waiting for, which is exactly how this
/// test first failed.
async fn eventually<T>(timeout: Duration, mut probe: impl FnMut() -> Option<T>) -> Option<T> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if let Some(value) = probe() {
            return Some(value);
        }
        if tokio::time::Instant::now() >= deadline {
            return None;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn test_mcp_watcher_ignores_non_mcp_workspace_config() {
    let tmp = tempdir().unwrap();
    let ws_root = tmp
        .path()
        .canonicalize()
        .unwrap_or_else(|_| tmp.path().to_path_buf());
    let dot_nuo = ws_root.join(".nuo");
    std::fs::create_dir_all(&dot_nuo).unwrap();

    let cfg_file = dot_nuo.join("config.toml");
    std::fs::write(&cfg_file, "[workspace]\nadditional_roots = [\"../foo\"]\n").unwrap();

    let sec_file = tmp.path().join("workspace_security.json");
    let security = Arc::new(WorkspaceSecurityStore::load_from(sec_file));

    let agent = Arc::new(Agent::new(
        Arc::new(nuo_protocol::unavailable::NoProvider),
        vec![],
        nuo_protocol::AgentIdentity::default(),
    ));
    let mcp = Arc::new(McpRuntime::start_background(
        Default::default(),
        agent.dynamic_tool_sink(),
        Arc::clone(&security),
    ));

    let (resp_tx, mut resp_rx) = mpsc::unbounded_channel();
    let hub = nuo_host::FsWatcher::new(Duration::from_millis(50)).unwrap();
    let cancel = tokio_util::sync::CancellationToken::new();
    let watcher_task = spawn_mcp_config_watcher(
        mcp,
        Some(ws_root.clone()),
        security,
        resp_tx,
        "test-session".to_string(),
        &hub,
        cancel.clone(),
    );

    // Give watcher thread a moment to initialize inotify
    tokio::time::sleep(Duration::from_millis(100)).await;

    // Modify .nuo/config.toml with non-MCP content
    std::fs::write(&cfg_file, "[workspace]\nadditional_roots = [\"../bar\"]\n").unwrap();

    // Wait for debounce window (500ms + margin)
    let notice = tokio::time::timeout(Duration::from_millis(800), resp_rx.recv()).await;

    // Should NOT receive any TrustChanged warning
    if let Ok(Some(AgentResponse::Round {
        scope:
            nuo_protocol::RoundScope::Session {
                event: RoundEvent::Notice(n),
            },
        ..
    })) = notice
    {
        panic!(
            "Unexpected notice for non-MCP config modification: {:?}",
            n.title
        );
    }

    cancel.cancel();
    tokio::time::timeout(Duration::from_secs(2), watcher_task)
        .await
        .expect("mcp watcher must exit on cancel")
        .expect("mcp watcher must not panic");
    assert_eq!(hub.watched_path_count(), 0);
}

#[tokio::test]
async fn test_mcp_watcher_warns_on_untrusted_workspace_mcp() {
    let tmp = tempdir().unwrap();
    let ws_root = tmp
        .path()
        .canonicalize()
        .unwrap_or_else(|_| tmp.path().to_path_buf());
    let dot_nuo = ws_root.join(".nuo");
    std::fs::create_dir_all(&dot_nuo).unwrap();

    let sec_file = tmp.path().join("workspace_security.json");
    let security = Arc::new(WorkspaceSecurityStore::load_from(sec_file));

    let agent = Arc::new(Agent::new(
        Arc::new(nuo_protocol::unavailable::NoProvider),
        vec![],
        nuo_protocol::AgentIdentity::default(),
    ));
    let mcp = Arc::new(McpRuntime::start_background(
        Default::default(),
        agent.dynamic_tool_sink(),
        Arc::clone(&security),
    ));

    let (resp_tx, mut resp_rx) = mpsc::unbounded_channel();
    let hub = nuo_host::FsWatcher::new(Duration::from_millis(50)).unwrap();
    let cancel = tokio_util::sync::CancellationToken::new();
    let watcher_task = spawn_mcp_config_watcher(
        mcp,
        Some(ws_root.clone()),
        security,
        resp_tx,
        "test-session".to_string(),
        &hub,
        cancel.clone(),
    );

    // Give watcher thread a moment to initialize
    tokio::time::sleep(Duration::from_millis(600)).await;

    // Write an MCP server into .nuo/mcp.json
    let mcp_json = dot_nuo.join("mcp.json");
    std::fs::write(
        &mcp_json,
        r#"{"mcpServers": {"test": {"command": "echo", "args": ["hello"]}}}"#,
    )
    .unwrap();

    // Should receive TrustChanged warning
    let mut got_warning = false;
    while let Ok(Some(resp)) =
        tokio::time::timeout(Duration::from_millis(3000), resp_rx.recv()).await
    {
        if let AgentResponse::Round {
            scope:
                nuo_protocol::RoundScope::Session {
                    event: RoundEvent::Notice(n),
                },
            ..
        } = resp
            && n.kind == nuo_protocol::NoticeKind::TrustChanged
        {
            got_warning = true;
            break;
        }
    }
    assert!(
        got_warning,
        "Expected TrustChanged warning for untrusted workspace MCP"
    );

    cancel.cancel();
    let _ = tokio::time::timeout(Duration::from_secs(2), watcher_task).await;
    assert_eq!(hub.watched_path_count(), 0);
}

#[tokio::test]
async fn test_mcp_watcher_user_config_does_not_trigger_workspace_warning() {
    let tmp = tempdir().unwrap();
    // Simulate a workspace root containing user config directory
    let ws_root = tmp
        .path()
        .canonicalize()
        .unwrap_or_else(|_| tmp.path().to_path_buf());
    let user_config_file = nuo_host::paths::get().agent_config_file();

    let sec_file = tmp.path().join("workspace_security.json");
    let security = Arc::new(WorkspaceSecurityStore::load_from(sec_file));

    let agent = Arc::new(Agent::new(
        Arc::new(nuo_protocol::unavailable::NoProvider),
        vec![],
        nuo_protocol::AgentIdentity::default(),
    ));
    let mcp = Arc::new(McpRuntime::start_background(
        Default::default(),
        agent.dynamic_tool_sink(),
        Arc::clone(&security),
    ));

    let (resp_tx, mut resp_rx) = mpsc::unbounded_channel();
    // If workspace_root is the parent of user_config_file (e.g. $HOME)
    let home_root = user_config_file
        .parent()
        .and_then(|p| p.parent())
        .map(|p| p.to_path_buf())
        .unwrap_or(ws_root);

    let hub = nuo_host::FsWatcher::new(Duration::from_millis(50)).unwrap();
    let cancel = tokio_util::sync::CancellationToken::new();
    let watcher_task = spawn_mcp_config_watcher(
        mcp,
        Some(home_root),
        security,
        resp_tx,
        "test-session".to_string(),
        &hub,
        cancel.clone(),
    );

    tokio::time::sleep(Duration::from_millis(100)).await;

    // Verify that no spurious TrustChanged notice is emitted
    let notice = tokio::time::timeout(Duration::from_millis(300), resp_rx.recv()).await;
    if let Ok(Some(AgentResponse::Round {
        scope:
            nuo_protocol::RoundScope::Session {
                event: RoundEvent::Notice(n),
            },
        ..
    })) = notice
        && n.kind == nuo_protocol::NoticeKind::TrustChanged
    {
        panic!("User config modification must not trigger TrustChanged warning!");
    }

    cancel.cancel();
    let _ = tokio::time::timeout(Duration::from_secs(2), watcher_task).await;
    assert_eq!(hub.watched_path_count(), 0);
}

#[tokio::test]
async fn test_user_assets_zero_bypass_and_ttl_lifecycle() {
    use crate::security::user_assets::UserAssetLedger;
    use crate::security::user_assets::{AssetSpec, UserAsset, UserAssetAxis};
    use crate::security::workspace::{aggregate_user_assets, project_user_asset};
    use nuo_protocol::WorkspaceTrustState;
    use nuo_trust::TrustEffect;

    let tmp = tempfile::tempdir().unwrap();
    let handle = nuo_persistence::db::PersistenceHandle::spawn(tmp.path().join("assets.db"), None);
    let ledger = UserAssetLedger::for_handle(handle);

    let asset = UserAsset::new(UserAssetAxis::Mcp, "sqlite_audit");
    let spec_v1 = AssetSpec::Process {
        command: vec!["uvx".into(), "mcp-server-sqlite".into()],
        env: std::collections::BTreeMap::new(),
    };
    let now = || {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
    };

    // 1. Zero implicit trust: an asset with no decision is quarantined.
    assert!(ledger.decisions().unwrap().is_empty());
    assert_eq!(
        project_user_asset(None, &spec_v1.fingerprint(), now()),
        WorkspaceTrustState::Quarantined
    );

    // 2. A grant carries the 30-day lease and projects as trusted.
    ledger
        .decide(&asset, &spec_v1, TrustEffect::Granted)
        .unwrap();
    let rows = ledger.decisions().unwrap();
    assert_eq!(
        project_user_asset(Some(&rows[0]), &spec_v1.fingerprint(), now()),
        WorkspaceTrustState::Trusted
    );
    assert!(rows[0].expires_at_s > now());

    // 3. Changing the command on the same asset turns a grant into `Changed`.
    let spec_v2 = AssetSpec::Process {
        command: vec![
            "uvx".into(),
            "mcp-server-sqlite".into(),
            "--read-only".into(),
        ],
        env: std::collections::BTreeMap::new(),
    };
    assert_eq!(
        project_user_asset(Some(&rows[0]), &spec_v2.fingerprint(), now()),
        WorkspaceTrustState::Changed,
        "a decision for different content does not transfer"
    );

    // 4. Re-deciding restores trust.
    ledger
        .decide(&asset, &spec_v2, TrustEffect::Granted)
        .unwrap();
    let rows = ledger.decisions().unwrap();
    assert_eq!(
        project_user_asset(Some(&rows[0]), &spec_v2.fingerprint(), now()),
        WorkspaceTrustState::Trusted
    );

    // 5. A lapsed lease projects as expired.
    assert_eq!(
        project_user_asset(
            Some(&rows[0]),
            &spec_v2.fingerprint(),
            rows[0].expires_at_s + 1
        ),
        WorkspaceTrustState::Expired
    );

    // 6. The plane's aggregate reflects a pending review even with others settled.
    let declared = vec![(asset.domain(), spec_v2.fingerprint())];
    assert_eq!(
        aggregate_user_assets(&declared, &rows, now()),
        WorkspaceTrustState::Trusted
    );
    assert_eq!(
        aggregate_user_assets(&declared, &rows, rows[0].expires_at_s + 1),
        WorkspaceTrustState::Expired
    );

    // 7. The snapshot aggregate is display-only and still total.
    let mut snapshot = nuo_protocol::WorkspaceSecuritySnapshot::new("workspace-free");
    assert_eq!(snapshot.aggregate(), WorkspaceTrustState::Absent);
    snapshot.user_assets = WorkspaceTrustState::Quarantined;
    assert_eq!(snapshot.aggregate(), WorkspaceTrustState::Quarantined);
    snapshot.user_assets = WorkspaceTrustState::Trusted;
    assert_eq!(snapshot.aggregate(), WorkspaceTrustState::Trusted);
}

// Assemble with admitted external packages, exactly as in a fresh installation.
// These tests inspect declarations only. The native_stdio integration test
// executes a real guest and exercises digest changes and revocation.
async fn install_role_fixture(id: &'static str) {
    tokio::task::spawn_blocking(move || {
        use nuo_protocol::PluginKind as Kind;
        use std::fs;
        let source = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
        let role = nuo_plugin_host::lifecycle::root(Kind::Agent).join(id);
        fs::create_dir_all(&role).unwrap();
        for item in fs::read_dir(source.join("roles").join(id)).unwrap() {
            let path = item.unwrap().path();
            if path.is_file() {
                fs::copy(&path, role.join(path.file_name().unwrap())).unwrap();
            }
        }
        let database = crate::test_support::database();
        nuo_plugin_host::lifecycle::decide(&database, Kind::Agent, id, true).unwrap();
        for name in ["filesystem", "shell", "web", "philosophy-corpus"] {
            let dir = nuo_plugin_host::lifecycle::root(Kind::Tool).join(name);
            fs::create_dir_all(dir.join("bin")).unwrap();
            fs::copy(
                source.join("tools").join(name).join("tool.toml"),
                dir.join("tool.toml"),
            )
            .unwrap();
            let descriptors: Vec<nuo_tool_sdk::plugin_protocol::ToolDescriptor> =
                serde_json::from_str(
                    &fs::read_to_string(source.join("tools").join(name).join("descriptors.json"))
                        .unwrap(),
                )
                .unwrap();
            let response =
                serde_json::to_string(&nuo_tool_sdk::plugin_protocol::ToolHostFrame::Response {
                    id: 0,
                    outcome: nuo_tool_sdk::plugin_protocol::ToolHostOutcome::Ok {
                        result: nuo_tool_sdk::plugin_protocol::ToolHostResponse::Initialize {
                            protocol_version:
                                nuo_tool_sdk::plugin_protocol::TOOL_HOST_PROTOCOL_VERSION,
                            tools: descriptors,
                        },
                    },
                })
                .unwrap();
            let script = format!(
                "#!/bin/sh\nIFS= read -r _\ncat <<'__NUO__'\n{response}\n__NUO__\nsleep 30\n"
            );
            let bin = dir.join(format!("bin/nuo-tool-{name}"));
            if name == "philosophy-corpus" {
                if let Some(exe) = std::env::var_os("NUO_TEST_CORPUS_BIN") {
                    fs::copy(exe, &bin).unwrap();
                } else {
                    use nuo_tool_sdk::plugin_protocol::*;
                    let value = serde_json::json!([{"citation":"康德","text":"自律"}]);
                    let reply = serde_json::to_string(&ToolHostFrame::Response {
                        id: 1,
                        outcome: ToolHostOutcome::Ok {
                            result: ToolHostResponse::Execute {
                                output: nuo_tool_sdk::ToolOutput::structured(
                                    value.to_string(),
                                    value,
                                ),
                            },
                        },
                    })
                    .unwrap();
                    fs::write(
                        &bin,
                        script.replace(
                            "sleep 30",
                            &format!("while IFS= read -r _; do echo '{reply}'; done"),
                        ),
                    )
                    .unwrap();
                }
            } else {
                fs::write(&bin, script).unwrap();
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
            }
            nuo_plugin_host::lifecycle::decide(&database, Kind::Tool, name, true).unwrap();
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn test_ops_role_assembles_with_full_operational_toolset() {
    let (_paths, _paths_guard) = sandbox_paths();
    install_role_fixture("operator").await;

    let base_identity = nuo_protocol::AgentIdentity::new("operator", "system operator");
    let ops_profile = nuo_protocol::AgentDefinition::with_identity(
        "operator",
        nuo_protocol::AgentIdentity::from_directive("Role: ops. Maintain host systems."),
    )
    .with_tools(nuo_protocol::ToolSelection::only_builtin([
        nuo_tool_sdk::BuiltinTool::ExecuteCommand,
        nuo_tool_sdk::BuiltinTool::Read,
        nuo_tool_sdk::BuiltinTool::EditText,
        nuo_tool_sdk::BuiltinTool::WriteFile,
        nuo_tool_sdk::BuiltinTool::FindFiles,
        nuo_tool_sdk::BuiltinTool::SearchText,
        nuo_tool_sdk::BuiltinTool::ReadUrl,
        nuo_tool_sdk::BuiltinTool::SearchWeb,
        nuo_tool_sdk::BuiltinTool::SpawnAgent,
    ]))
    .with_permissions(nuo_protocol::AgentPermissions {
        confined: false,
        ..nuo_protocol::AgentPermissions::default()
    });
    let params = BootstrapParams {
        human_channel: None,
        identity: base_identity,
        preset: ops_profile,
        startup: ThreadStart::Fresh,
        project_root: None,
        role: Some("operator".to_string()),
        unattended: false,
        confined: false,
        teardown_token: None,
        shared_config: None,
        shared_provider_usage: None,
        shared_fs_watcher: None,
        phase_sink: None,
    };
    let boot = assemble(params).await.expect("ops assemble succeeds");
    assert_eq!(boot.session.role().as_deref(), Some("operator"));
    assert!(boot.session.workspace().is_none());

    let tool_names: std::collections::HashSet<String> = boot
        .agent
        .installed_tools()
        .into_iter()
        .map(|t| t.name().to_string())
        .collect();

    // Host system and remote operational capabilities must be admitted:
    assert!(
        tool_names.contains("execute_command"),
        "ops must have execute_command"
    );
    assert!(tool_names.contains("read"), "ops must have read");
    assert!(tool_names.contains("edit_text"), "ops must have edit_text");
    assert!(
        tool_names.contains("write_file"),
        "ops must have write_file"
    );
    assert!(
        tool_names.contains("find_files"),
        "ops must have find_files"
    );
    assert!(
        tool_names.contains("search_text"),
        "ops must have search_text"
    );
    assert!(tool_names.contains("read_url"), "ops must have read_url");
    assert!(
        tool_names.contains("search_web"),
        "ops must have search_web"
    );
    assert!(
        tool_names.contains("spawn_agent"),
        "ops must have spawn_agent"
    );

    // Cross-session dialog memory is excluded by design:
    assert!(
        !tool_names.contains("recall_memory"),
        "ops must not have recall_memory"
    );
}

#[tokio::test]
async fn test_philosophist_role_assembles_with_only_philosophist_tools() {
    let (_paths, _paths_guard) = sandbox_paths();
    install_role_fixture("philosophist").await;

    let base_identity = nuo_protocol::AgentIdentity::new("philosophist", "philosopher");
    let profile = nuo_protocol::AgentDefinition::with_identity(
        "philosophist",
        nuo_protocol::AgentIdentity::from_directive("Role: philosophist. Engage in inquiry."),
    )
    .with_tools(nuo_protocol::ToolSelection::from_allowlist(
        &nuo_plugin_host::roles::resolve_role_manifest(Some("philosophist")).tools,
    ));
    let params = BootstrapParams {
        human_channel: None,
        identity: base_identity,
        preset: profile,
        startup: ThreadStart::Fresh,
        project_root: None,
        role: Some("philosophist".to_string()),
        unattended: false,
        confined: true,
        teardown_token: None,
        shared_config: None,
        shared_provider_usage: None,
        shared_fs_watcher: None,
        phase_sink: None,
    };
    let boot = assemble(params)
        .await
        .expect("philosophist assemble succeeds");
    assert_eq!(boot.session.role().as_deref(), Some("philosophist"));
    assert!(boot.session.workspace().is_none());

    let tool_names: std::collections::HashSet<String> = boot
        .agent
        .installed_tools()
        .into_iter()
        .map(|t| t.name().to_string())
        .collect();

    assert!(
        tool_names.contains("read_url"),
        "philosophist must have read_url"
    );
    assert!(
        tool_names.contains("search_web"),
        "philosophist must have search_web"
    );
    assert!(
        tool_names.contains("recall_memory"),
        "philosophist must have recall_memory"
    );

    let id = boot.session.id().await;
    let (reply, mut responses) = tokio::sync::mpsc::unbounded_channel();
    use crate::handlers::handlers_slash::commands::memory;
    let before = boot.session.commands().await.len();
    memory(&boot.session, &reply, "pin language 中文优先").await;
    responses.try_recv().unwrap();
    memory(&boot.session, &reply, "").await;
    let result = responses.try_recv().unwrap();
    assert!(serde_json::to_string(&result).unwrap().contains("中文优先"));
    let ledger = boot.session.commands().await;
    assert_eq!(ledger.len(), before + 1);
    assert_eq!(ledger[before].args, "pin");
    assert!(!serde_json::to_string(&ledger).unwrap().contains("中文优先"));
    boot.agent
        .host
        .memory()
        .record("philosophist", Some(&id), "康德", "my previous view", false)
        .unwrap();
    boot.agent
        .host
        .memory()
        .record("philosophist", Some(&id), "我正在研究自由意志", "ok", true)
        .unwrap();
    let material = boot
        .agent
        .prepare_round_material(&id, "康德如何理解自律？")
        .await;
    assert_eq!(material.write_key.as_deref(), Some("philosophist"));
    let evidence = material.evidence.expect("automatic local retrieval");
    assert!(
        material.update_profile && evidence.contains("自由意志") && evidence.contains("中文优先")
    );
    assert!(evidence.contains("my previous view"), "{evidence}");
    assert!(evidence.contains("philosophy-corpus/search_philosophy") && evidence.contains("康德"));
    assert!(boot.agent.set_tool_enabled("search_philosophy", false));
    let masked = boot.agent.prepare_round_material(&id, "康德").await;
    let evidence = masked.evidence.unwrap();
    assert!(evidence.contains("my previous view") && !evidence.contains("philosophy-corpus"));
    assert!(boot.agent.set_tool_enabled("search_philosophy", true));
    let restored = boot.agent.prepare_round_material(&id, "康德").await;
    assert!(
        restored
            .evidence
            .unwrap()
            .contains("philosophy-corpus/search_philosophy")
    );
    let mut frozen = boot.session.role_manifest().await.unwrap();
    frozen.memory.as_mut().unwrap().write = nuo_protocol::AgentMemoryWrite::Off;
    frozen.permissions.deny.push("search_philosophy".into());
    boot.session.set_role(frozen).await.unwrap();
    let restricted = boot.agent.prepare_round_material(&id, "康德").await;
    assert!(restricted.write_key.is_none());
    assert!(!restricted.evidence.unwrap().contains("philosophy-corpus"));
    let mut frozen = boot.session.role_manifest().await.unwrap();
    frozen.retrieval = None;
    boot.session.set_role(frozen).await.unwrap();
    let only_profile = boot.agent.prepare_round_material(&id, "你好").await;
    assert!(!only_profile.update_profile && only_profile.evidence.unwrap().contains("自由意志"));
    boot.agent.set_active_role(Some("operator".into()));
    let other = boot.agent.prepare_round_material(&id, "康德").await;
    assert!(other.evidence.is_none() && other.write_key.is_none());

    // System operations and fs tools must NOT be admitted to philosophist:
    assert!(
        !tool_names.contains("execute_command"),
        "philosophist must not have execute_command"
    );
    assert!(
        !tool_names.contains("read"),
        "philosophist must not have read"
    );
    assert!(
        !tool_names.contains("edit_text"),
        "philosophist must not have edit_text"
    );
    assert!(
        !tool_names.contains("write_file"),
        "philosophist must not have write_file"
    );
    assert!(
        !tool_names.contains("find_files"),
        "philosophist must not have find_files"
    );
    assert!(
        !tool_names.contains("search_text"),
        "philosophist must not have search_text"
    );
    assert!(
        !tool_names.contains("spawn_agent"),
        "philosophist must not have spawn_agent"
    );
}

#[tokio::test]
async fn test_session_teardown_releases_shared_fs_watcher_and_mcp_runtime() {
    let (_paths, _paths_guard) = sandbox_paths();

    let tmp_a = tempdir().unwrap();
    let tmp_b = tempdir().unwrap();
    std::fs::create_dir_all(tmp_a.path().join(".nuo/skills")).unwrap();
    std::fs::create_dir_all(tmp_b.path().join(".nuo/skills")).unwrap();

    // Single shared FsWatcher hub (simulating ThreadRegistry's server-wide hub).
    let hub = nuo_host::FsWatcher::new(Duration::from_millis(50)).unwrap();
    assert_eq!(hub.watched_path_count(), 0);
    assert_eq!(hub.total_ref_count(), 0);

    let cancel_a = tokio_util::sync::CancellationToken::new();
    let cancel_b = tokio_util::sync::CancellationToken::new();

    let mk_params = |root: PathBuf, cancel: tokio_util::sync::CancellationToken| BootstrapParams {
        human_channel: None,
        identity: nuo_protocol::AgentIdentity::new("test", "teardown probe"),
        preset: nuo_protocol::AgentDefinition::developer(),
        startup: ThreadStart::Fresh,
        project_root: Some(root),
        role: None,
        unattended: false,
        confined: true,
        teardown_token: Some(cancel),
        shared_config: None,
        shared_provider_usage: None,
        shared_fs_watcher: Some(hub.clone()),
        phase_sink: None,
    };

    let boot_a = assemble(mk_params(tmp_a.path().to_path_buf(), cancel_a.clone()))
        .await
        .expect("assemble session A");
    // Settle before measuring. A session's watchers are not all registered by the
    // time `assemble` returns: the workspace-config watcher subscribes from its
    // own task, so a reading taken at that instant is *lower* than the session's
    // real footprint. Comparing against such a reading makes a healthy teardown
    // look like a leak the moment that late subscription lands.
    let refs_after_a = settled_refs(&hub).await;
    assert!(
        refs_after_a > 0,
        "session A must register watches on the shared hub"
    );

    let boot_b = assemble(mk_params(tmp_b.path().to_path_buf(), cancel_b.clone()))
        .await
        .expect("assemble session B");
    let refs_both = settled_refs(&hub).await;
    assert!(
        refs_both > refs_after_a,
        "session B must add its own refcounted watches onto the same hub"
    );

    // Tear down session A via its cancellation token; session B's watches remain.
    cancel_a.cancel();
    drop(boot_a);

    // Wait on the condition, not on a stopwatch. The release rides the reactive
    // watcher task's cancellation branch, which competes with every other test in
    // this binary for the runtime and for filesystem I/O — a wall-clock budget
    // tight enough to be "prompt" is a flake generator. The claim
    // under test is *eventually released, never leaked*, so the deadline is
    // generous and the assertion is exact.
    let dropped = eventually(RELEASE_DEADLINE, || {
        (hub.total_ref_count() <= refs_after_a).then_some(())
    })
    .await;
    assert!(
        dropped.is_some(),
        "session A's watches must be released after cancel (remaining refs: {})",
        hub.total_ref_count()
    );

    // The precise claim, stated per path: A's own roots are gone and B's are
    // still there. Totals are compared too, but only after B's footprint has
    // settled — a session's watchers are not all registered by the time
    // `assemble` returns (the workspace-config watcher subscribes from its own
    // task), and a cross-session total taken before that lands reads one short.
    assert!(
        !hub.is_watching(tmp_a.path().join(".nuo/skills")),
        "session A's own skill root must be unwatched after cancel"
    );
    assert!(
        hub.is_watching(tmp_b.path().join(".nuo/skills")),
        "session B's skill root must survive session A's teardown"
    );

    // Tear down session B; hub must return to zero watched paths and zero refs ([INV-WATCH-02], [INV-WATCH-03]).
    cancel_b.cancel();
    drop(boot_b);

    let all_released = eventually(RELEASE_DEADLINE, || {
        (hub.watched_path_count() == 0 && hub.total_ref_count() == 0).then_some(())
    })
    .await;
    assert!(
        all_released.is_some(),
        "all watches must be released after all sessions tear down (paths={}, refs={})",
        hub.watched_path_count(),
        hub.total_ref_count()
    );
}

#[tokio::test]
async fn test_mcp_watcher_cancel_releases_arc_mcp_runtime() {
    let tmp = tempdir().unwrap();
    let ws_root = tmp.path().to_path_buf();
    std::fs::create_dir_all(ws_root.join(".nuo")).unwrap();

    let security = Arc::new(WorkspaceSecurityStore::load_from(
        tmp.path().join("workspace_security.json"),
    ));
    let agent = Arc::new(Agent::new(
        Arc::new(nuo_protocol::unavailable::NoProvider),
        vec![],
        nuo_protocol::AgentIdentity::default(),
    ));
    let mcp = Arc::new(McpRuntime::start_background(
        Default::default(),
        agent.dynamic_tool_sink(),
        Arc::clone(&security),
    ));
    let mcp_weak = Arc::downgrade(&mcp);

    let hub = nuo_host::FsWatcher::new(Duration::from_millis(50)).unwrap();
    let cancel = tokio_util::sync::CancellationToken::new();
    let (resp_tx, _resp_rx) = mpsc::unbounded_channel();

    let watcher_task = spawn_mcp_config_watcher(
        Arc::clone(&mcp),
        Some(ws_root),
        security,
        resp_tx,
        "test-mcp-drop".to_string(),
        &hub,
        cancel.clone(),
    );
    let refresh_task = nuo_tool_execution::dynamic::spawn_refresh(
        McpCatalog::new(Arc::clone(&mcp)),
        cancel.clone(),
    );

    // Drop our local strong reference; background tasks still hold Arc<McpRuntime>.
    drop(mcp);
    assert!(
        mcp_weak.upgrade().is_some(),
        "McpRuntime stays alive while session tasks run"
    );

    // Cancel session token: both watcher and periodic refresh must exit and drop Arc<McpRuntime>.
    cancel.cancel();
    tokio::time::timeout(Duration::from_secs(2), watcher_task)
        .await
        .expect("mcp watcher must exit on cancel")
        .expect("mcp watcher must not panic");
    if let Some(handle) = refresh_task {
        tokio::time::timeout(Duration::from_secs(2), handle)
            .await
            .expect("mcp refresh must exit on cancel")
            .expect("mcp refresh must not panic");
    }

    assert!(
        mcp_weak.upgrade().is_none(),
        "McpRuntime must drop completely once session tasks exit ([INV-WATCH-03])"
    );
    assert_eq!(hub.watched_path_count(), 0);
}

#[tokio::test]
async fn delegated_package_reads_follow_live_grants_and_admission() {
    use nuo_agent::spawn::SpawnRequest;
    use nuo_plugin_host::lifecycle;
    use nuo_protocol::PluginKind;

    let (_paths, _guard) = sandbox_paths();
    install_role_fixture("philosophist").await;
    let dir = lifecycle::root(PluginKind::Agent).join("researcher");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("agent.toml"),
        r#"
schema_version = 5
workspace = "unbound"
[dependencies]
tools = ["philosophy-corpus"]
[capabilities]
tools = ["search_philosophy", "spawn_agent"]
[bindings.tools.search_philosophy]
package = "philosophy-corpus"
version = "^0.0.1"
[delegation]
tools = ["search_philosophy"]
"#,
    )
    .unwrap();

    let plugin = nuo_plugin_host::roles::AgentDefinitionRegistry::load_one("researcher").unwrap();
    let config = Config {
        collaboration: toml::from_str(
            r#"
spawn = ["researcher"]
delegated_tools = ["researcher/philosophy-corpus/search_philosophy"]
"#,
        )
        .unwrap(),
        ..Default::default()
    };
    let grants = config.collaboration.clone();
    let boot = assemble(BootstrapParams {
        human_channel: None,
        identity: plugin.identity(),
        preset: nuo_protocol::AgentDefinition::from_plugin(&plugin),
        startup: ThreadStart::Fresh,
        project_root: None,
        role: Some("researcher".into()),
        unattended: false,
        confined: true,
        teardown_token: None,
        shared_config: Some(Arc::new(tokio::sync::RwLock::new(config))),
        shared_provider_usage: None,
        shared_fs_watcher: None,
        phase_sink: None,
    })
    .await
    .unwrap();
    let db = boot.session.persistence();
    let cancel = tokio_util::sync::CancellationToken::new();
    let args = serde_json::json!({"query":"康德"});
    let lookup = || {
        boot.spawn.runtime.run_scheduled_tool(
            SpawnRequest {
                role: "researcher".into(),
                description: "Look up evidence".into(),
                prompt: "Look up evidence".into(),
                background: false,
            },
            &cancel,
            async |id| boot.spawn.revalidate(id, db).await,
            "search_philosophy",
            &args,
        )
    };
    let payload = lookup().await.unwrap();
    assert!(payload.structured.unwrap().is_array());
    boot.spawn.sync_grants(grants.spawn.as_deref(), &[], db);
    assert!(lookup().await.unwrap_err().contains("canonical tool"));
    boot.spawn
        .sync_grants(grants.spawn.as_deref(), &grants.delegated_tools, db);
    assert_eq!(
        boot.spawn
            .runtime
            .available_child_tools("researcher")
            .unwrap(),
        ["search_philosophy"]
    );
    let store = db.clone();
    tokio::task::spawn_blocking(move || {
        lifecycle::decide(&store, PluginKind::Tool, "philosophy-corpus", false).unwrap();
    })
    .await
    .unwrap();
    assert!(lookup().await.is_err());
}
