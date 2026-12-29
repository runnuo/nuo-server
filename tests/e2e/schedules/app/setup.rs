use super::*;

#[test]
#[ignore = "requires NUO_TEST_HUMAN_REVIEW_EXT"]
fn setup_effect_is_bound_to_one_write_and_reconciles_lost_acknowledgement() -> Result<()> {
    let _serial = crate::support::serial();
    let sandbox = Sandbox::new()?;
    let mock = MockProvider::with_response(ANSWER)?;
    let bin = binary_path()?;
    let session = seed_parent(&sandbox, &mock, &bin)?;
    let package = std::env::var("NUO_TEST_HUMAN_REVIEW_EXT")?;
    let output = Cli::new(&server_binary(), &sandbox)
        .args(["app", "install", &package])
        .success()?;
    let installed: Value = serde_json::from_slice(&output.stdout)?;
    let digest = installed["sha256"].as_str().unwrap();
    let config = sandbox.config_dir().join("server.toml");
    let initial = "# preserve the original config\n[collaboration]\nspawn = [\"explore\"]\n";
    sandbox.write_file(&config, initial)?;
    let command = |seconds: &str| {
        Cli::new(&bin, &sandbox)
            .args([
                "action", "--setup", digest, "review", &session, "--json", "--set",
            ])
            .arg(format!("plan.human_wait_secs={seconds}"))
    };
    let daemon = start(&sandbox, &bin)?;
    for invalid in ["0", "86401", "-1"] {
        assert!(!command(invalid).output()?.status.success());
    }
    let preview: Value = serde_json::from_slice(&command("120").success()?.stdout)?;
    let token = preview["confirm"].as_str().expect("approval token");
    assert!(preview["confirm_expires_at"].is_string());
    assert!(
        !command("121")
            .args(["--apply", token])
            .output()?
            .status
            .success()
    );
    assert_eq!(std::fs::read_to_string(&config)?, initial);
    stop(daemon);

    let daemon = start(&sandbox, &bin)?;
    let apply = || command("120").args(["--apply", token]);
    let applied: Value = serde_json::from_slice(&apply().success()?.stdout)?;
    assert_eq!(applied["applied"], true);
    assert!(applied["confirm"].is_null());
    let saved = std::fs::read_to_string(&config)?;
    assert!(saved.contains("human_wait_secs = 120"));
    assert_eq!(preview["plan"], applied["plan"]);
    stop(daemon);

    // Recreate the exact crash boundary after target replacement and before
    // the journal's final acknowledgement. Keep the real postcondition hash.
    let path = sandbox
        .data_dir()
        .join("workflow-approvals")
        .join(format!("{token}.json"));
    let mut journal: Value = serde_json::from_slice(&std::fs::read(&path)?)?;
    let applied = journal["state"]["applied"].clone();
    assert!(applied["expected"].is_array());
    journal["state"] = json!({"uncertain":applied});
    std::fs::write(&path, serde_json::to_vec(&journal)?)?;
    let conflicting = format!("{saved}\n# concurrent owner change\n");
    sandbox.write_file(&config, &conflicting)?;
    let daemon = start(&sandbox, &bin)?;
    let conflict = apply().output()?;
    assert!(!conflict.status.success());
    let error = String::from_utf8(conflict.stderr)?;
    assert!(error.contains("outcome uncertain"), "{error}");
    assert_eq!(std::fs::read_to_string(&config)?, conflicting);
    let untouched: Value = serde_json::from_slice(&std::fs::read(&path)?)?;
    assert_eq!(untouched["state"], journal["state"]);
    stop(daemon);

    sandbox.write_file(&config, &saved)?;
    let daemon = start(&sandbox, &bin)?;
    let repeated = apply().output()?;
    assert!(!repeated.status.success());
    let error = String::from_utf8(repeated.stderr)?;
    assert!(error.contains("already applied"), "{error}");
    let final_record: Value = serde_json::from_slice(&std::fs::read(&path)?)?;
    assert_eq!(final_record["state"]["applied"], applied);
    assert_eq!(std::fs::read_to_string(&config)?, saved);
    stop(daemon);
    Ok(())
}

#[test]
#[ignore = "requires NUO_TEST_REVIEW_APP"]
fn owner_setup_requires_current_review_and_separate_trigger() -> Result<()> {
    let _serial = crate::support::serial();
    let sandbox = Sandbox::new()?;
    let mock = MockProvider::with_response(ANSWER)?;
    let bin = binary_path()?;
    let session = seed_parent(&sandbox, &mock, &bin)?;
    let path = std::env::var("NUO_TEST_REVIEW_APP")?;
    let installed = Cli::new(&server_binary(), &sandbox)
        .args(["app", "install", &path])
        .success()?;
    let pkg: Value = serde_json::from_slice(&installed.stdout)?;
    let sha = pkg["sha256"].as_str().unwrap();
    let config = sandbox.config_dir().join("server.toml");
    let original = "# keep this\n[collaboration]\nspawn = [] # explicit\n";
    sandbox.write_file(&config, original)?;
    let daemon = start(&sandbox, &bin)?;
    let requests = super::super::streamed(&mock).len();
    let list = Cli::new(&bin, &sandbox)
        .args(["action", "--setup", "--json"])
        .success()?;
    assert!(String::from_utf8(list.stdout)?.contains(sha));
    let command = || {
        Cli::new(&bin, &sandbox).args([
            "action",
            "--setup",
            sha,
            "audit",
            &session,
            "--prompt",
            "Check the timeout",
            "--json",
        ])
    };
    let preview = || -> Result<Value> { Ok(serde_json::from_slice(&command().success()?.stdout)?) };
    let first = preview()?;
    assert_eq!(first["added_grants"], json!(["explore"]), "{first}");
    assert_eq!(std::fs::read_to_string(&config)?, original);
    let altered = Cli::new(&bin, &sandbox)
        .args([
            "action",
            "--setup",
            sha,
            "audit",
            &session,
            "--prompt",
            "different",
            "--apply",
            first["confirm"].as_str().unwrap(),
        ])
        .output()?;
    assert!(!altered.status.success());
    assert_eq!(std::fs::read_to_string(&config)?, original);
    let conflict = format!(
        r#"{original}
[[schedules]]
id="another"
session="{session}"
agent="explore"
prompt="unrelated"
on_event="other"
"#
    );
    sandbox.write_file(&config, &conflict)?;
    let refused = command().output()?;
    assert!(!refused.status.success());
    let error = String::from_utf8(refused.stderr)?;
    assert!(error.contains("another enabled schedule"), "{error}");
    assert_eq!(std::fs::read_to_string(&config)?, conflict);
    let changed = format!("{original}# concurrent edit\n");
    sandbox.write_file(&config, &changed)?;
    let apply =
        |review: &Value| command().args(["--apply", review["confirm"].as_str().expect("ready")]);
    assert!(!apply(&first).output()?.status.success());
    assert_eq!(std::fs::read_to_string(&config)?, changed);
    let current = preview()?;
    let reply: Value = serde_json::from_slice(&apply(&current).success()?.stdout)?;
    assert_eq!(reply["applied"], true);
    assert!(!apply(&current).output()?.status.success());
    let saved = std::fs::read_to_string(&config)?;
    for fragment in [
        "# explicit",
        "# concurrent edit",
        "Check the timeout",
        "manual-",
    ] {
        assert!(saved.contains(fragment), "{saved}");
    }
    assert!(!saved.contains("every_secs"));
    assert_eq!(
        nuo_persistence::config::ScheduleSettings::parse_source(&saved)?
            .spawn
            .unwrap(),
        ["explore"]
    );
    assert_eq!(super::super::streamed(&mock).len(), requests);
    mock.queue_json_replies([
        json!({"approved":true,"reason":"ok"}),
        json!({"approved":true,"reason":"ok"}),
    ]);
    Cli::new(&bin, &sandbox)
        .args(["action", "audit", "run", "first-request"])
        .success()?;
    wait_success(&sandbox, "audit", "finished", 1)?;
    stop(daemon);
    Ok(())
}

#[test]
#[ignore = "requires NUO_TEST_SCOUT_APP and NUO_TEST_WEB_PACKAGE"]
fn scout_setup_requires_web_approval_and_preserves_default_grants() -> Result<()> {
    let _serial = crate::support::serial();
    let sandbox = Sandbox::new()?;
    let bin = binary_path()?;
    let server = server_binary();
    let mock = MockProvider::with_response(ANSWER)?;
    let session = seed_parent(&sandbox, &mock, &bin)?;
    let daemon = start(&sandbox, &bin)?;
    let requests = super::super::streamed(&mock).len();
    let plugin = |args: &[&str]| -> Result<Vec<u8>> {
        Ok(Cli::new(&server, &sandbox)
            .arg("plugin")
            .args(args.iter().copied())
            .success()?
            .stdout)
    };
    plugin(&["install", &std::env::var("NUO_TEST_WEB_PACKAGE")?])?;
    let source = std::env::var("NUO_TEST_SCOUT_APP")?;
    let result: Value = serde_json::from_slice(&plugin(&["check", &source])?)?;
    let digest = result["digest"].as_str().unwrap();
    plugin(&["install", &source])?;
    for (group, name) in [
        ("agents", "scout"),
        ("agents", "reviewer"),
        ("workflows", "scout"),
    ] {
        plugin(&["activate", digest, group, name])?;
    }
    let inventory: nuo_protocol::PluginInventory =
        serde_json::from_slice(&plugin(&["list", "--json"])?)?;
    let revision = &inventory.bundles[0];
    assert_eq!(revision.input_defaults["sources.count"], "2");
    let listed = Cli::new(&bin, &sandbox)
        .args(["action", "--setup"])
        .success()?;
    assert!(
        String::from_utf8(listed.stdout)?.contains("sources.1.url=https://blog.rust-lang.org/")
    );
    let setup = || {
        Cli::new(&bin, &sandbox).args([
            "action",
            "--setup",
            &revision.digest,
            "watch",
            &session,
            "--json",
        ])
    };
    let preview = || -> Result<Value> { Ok(serde_json::from_slice(&setup().success()?.stdout)?) };
    let blocked = preview()?;
    assert!(blocked["confirm"].is_null(), "{blocked}");
    assert!(
        blocked["readiness"]["issues"]
            .to_string()
            .contains("tool_admission"),
        "{blocked}"
    );
    plugin(&["approve", "tool", "web"])?;
    let ready = preview()?;
    assert_eq!(ready["readiness"]["issues"], json!([]), "{ready}");
    let token = ready["confirm"].as_str().unwrap();
    plugin(&["revoke", "tool", "web"])?;
    assert!(!setup().args(["--apply", token]).output()?.status.success());
    plugin(&["approve", "tool", "web"])?;
    for invalid in [
        "sources.1.url=http://localhost/a",
        "sources.1.domain=index",
        "sources.count=3",
        "ttl_secs=50",
        "discover=yes",
        "plan.remote_actions=run",
        "plan.max_tasks=0",
        "plan.notify=maybe",
        "plan.cooldown_secs=0",
        "agent=explore",
    ] {
        assert!(
            !setup().args(["--set", invalid]).output()?.status.success(),
            "{invalid}"
        );
    }
    let configured = || {
        setup().args([
            "--set",
            "sources.1.url=https://one.example/news",
            "--set",
            "sources.1.publisher=one",
            "--set",
            "ttl_secs=7200",
            "--set",
            "discover=true",
            "--set",
            "plan.cooldown_secs=120",
            "--set",
            "plan.notify=off",
            "--set",
            "plan.max_cost_nano_usd=5000000",
        ])
    };
    assert!(
        !configured()
            .args(["--apply", token])
            .output()?
            .status
            .success()
    );
    assert!(
        !configured()
            .args(["--set", "ttl_secs=300"])
            .output()?
            .status
            .success()
    );
    let review: Value = serde_json::from_slice(&configured().success()?.stdout)?;
    assert_eq!(review["max_cost_nano_usd"], 5000000);
    configured()
        .args(["--apply", review["confirm"].as_str().unwrap()])
        .success()?;
    let cfg =
        nuo_persistence::config::ScheduleSettings::read(&sandbox.config_dir().join("server.toml"))?;
    let grants = cfg.spawn.unwrap();
    assert_eq!(grants.len(), 4);
    assert!(grants.contains(&"explore".to_owned()) && grants.contains(&"skill".to_owned()));
    for id in revision.manifest.agent_bindings.values() {
        assert!(grants.contains(id));
    }
    let plan = &cfg.schedules[0];
    assert_eq!(plan.cooldown_secs, Some(120));
    assert_eq!(
        plan.tracking.unwrap().notify,
        nuo_persistence::config::Notify::Off
    );
    let app = plan.app.as_ref().unwrap();
    assert_eq!(app.pages.len(), 2);
    assert_eq!(app.pages[0], "https://one.example/news");
    assert_eq!(app.settings["sources"][0]["url"], app.pages[0]);
    assert_eq!(app.settings["ttl_secs"], 7200);
    assert_eq!(app.settings["discover"], true);
    assert_eq!(app.max_cost_nano_usd, Some(5000000));
    let manage = |args: &[&str]| {
        Cli::new(&bin, &sandbox)
            .args(["action", "--manage", "watch", "--json"])
            .args(args.iter().copied())
    };
    for args in [
        &["pause"][..],
        &[
            "edit",
            "--set",
            "sources.2.url=https://two.example/post",
            "--set",
            "ttl_secs=600",
        ][..],
    ] {
        let review: Value = serde_json::from_slice(&manage(args).success()?.stdout)?;
        manage(args)
            .args(["--apply", review["confirm"].as_str().unwrap()])
            .success()?;
    }
    let edited =
        nuo_persistence::config::ScheduleSettings::read(&sandbox.config_dir().join("server.toml"))?;
    assert!(!edited.schedules[0].enabled);
    let app = edited.schedules[0].app.as_ref().unwrap();
    assert_eq!(app.pages[1], "https://two.example/post");
    assert_eq!(app.settings["sources"][1]["url"], app.pages[1]);
    assert_eq!(app.settings["ttl_secs"], 600);
    assert!(
        !manage(&["edit", "--set", "plan.max_cost_nano_usd=6000000"])
            .output()?
            .status
            .success()
    );
    assert_eq!(super::super::streamed(&mock).len(), requests);
    stop(daemon);
    Ok(())
}

#[test]
#[ignore = "requires NUO_TEST_SCOUT_APP and NUO_TEST_WEB_PACKAGE"]
fn live_hosted_session_syncs_new_spawn_grants_without_restart() -> Result<()> {
    let _serial = crate::support::serial();
    let sandbox = Sandbox::new()?;
    let bin = binary_path()?;
    let server = server_binary();
    let mock = MockProvider::with_response(ANSWER)?;
    let session = seed_parent(&sandbox, &mock, &bin)?;
    let daemon = start(&sandbox, &bin)?;
    let plugin = |args: &[&str]| -> Result<Vec<u8>> {
        Ok(Cli::new(&server, &sandbox)
            .arg("plugin")
            .args(args.iter().copied())
            .success()?
            .stdout)
    };
    plugin(&["install", &std::env::var("NUO_TEST_WEB_PACKAGE")?])?;
    plugin(&["approve", "tool", "web"])?;
    let source = std::env::var("NUO_TEST_SCOUT_APP")?;
    let checked: Value = serde_json::from_slice(&plugin(&["check", &source])?)?;
    let ext_rev = checked["digest"].as_str().unwrap();
    plugin(&["install", &source])?;
    for (group, member) in [
        ("agents", "scout"),
        ("agents", "discoverer"),
        ("agents", "reviewer"),
        ("workflows", "scout"),
        ("workflows", "scout-discover"),
    ] {
        plugin(&["activate", ext_rev, group, member])?;
    }
    let inventory: nuo_protocol::PluginInventory =
        serde_json::from_slice(&plugin(&["list", "--json"])?)?;
    let wf_scout = inventory
        .bundles
        .iter()
        .find(|b| b.manifest.id == "scout")
        .ok_or("scout workflow missing")?;
    let wf_discover = inventory
        .bundles
        .iter()
        .find(|b| b.manifest.id == "scout-discover")
        .ok_or("scout-discover workflow missing")?;

    let apply_setup = |digest: &str, plan_id: &str, extra: &[&str]| -> Result<Value> {
        let preview: Value = serde_json::from_slice(
            &Cli::new(&bin, &sandbox)
                .args(["action", "--setup", digest, plan_id, &session, "--json"])
                .args(extra.iter().copied())
                .success()?
                .stdout,
        )?;
        let confirm = preview["confirm"]
            .as_str()
            .ok_or_else(|| format!("setup {plan_id} blocked: {preview}"))?;
        let applied: Value = serde_json::from_slice(
            &Cli::new(&bin, &sandbox)
                .args([
                    "action", "--setup", digest, plan_id, &session, "--apply", confirm, "--json",
                ])
                .args(extra.iter().copied())
                .success()?
                .stdout,
        )?;
        assert_eq!(applied["applied"], true, "{applied}");
        Ok(applied)
    };

    // 1. Set up and trigger `scout` so the parent session becomes HOT in memory
    //    with a SpawnCatalog that does NOT yet include `nx-discoverer-*`.
    apply_setup(
        &wf_scout.digest,
        "warm-scout",
        &[
            "--set",
            "sources.1.url=https://one.example/a",
            "--set",
            "sources.1.publisher=pub-a",
            "--set",
            "sources.2.url=https://two.example/b",
            "--set",
            "sources.2.publisher=pub-b",
            "--set",
            "plan.max_runs=1",
        ],
    )?;
    let bad_claim = json!({"key":"v","summary":"1.0","url":"https://one.example/a"});
    mock.queue_json_replies([bad_claim.clone(), bad_claim.clone()]);
    Cli::new(&bin, &sandbox)
        .args(["action", "warm-scout", "run", "w1"])
        .success()?;
    let warmed = super::super::wait_for(&sandbox, "warm-scout", |row| {
        row["attempts"].as_u64().unwrap_or(0) >= 1 && row["active"].is_null()
    })?;
    assert!(
        warmed["app"]["requests"].as_u64().unwrap_or(0) > 0,
        "{warmed}"
    );

    // 2. Without restarting the daemon or closing the hosted parent session,
    //    set up `scout-discover` (adding `nx-discoverer-*` to `[collaboration].spawn`).
    apply_setup(
        &wf_discover.digest,
        "hot-discover",
        &[
            "--set",
            "sources.1.url=https://one.example/a",
            "--set",
            "sources.1.publisher=pub-a",
            "--set",
            "sources.2.url=https://two.example/b",
            "--set",
            "sources.2.publisher=pub-b",
            "--set",
            "discover=true",
            "--set",
            "plan.max_runs=1",
        ],
    )?;

    // Inspecting readiness must immediately show the hosted session has `nx-discoverer-*`
    // (zero SessionAgent issue, no restart required).
    let inspected: Value = serde_json::from_slice(
        &Cli::new(&bin, &sandbox)
            .args(["action", "--inspect", "hot-discover", "--json"])
            .success()?
            .stdout,
    )?;
    assert_eq!(
        inspected["runtime"]["readiness"]["parent"], "hosted",
        "{inspected}"
    );
    assert_eq!(
        inspected["runtime"]["readiness"]["issues"],
        json!([]),
        "{inspected}"
    );

    // 3. Immediately trigger `hot-discover` on the SAME live hosted session and prove
    //    `nx-discoverer-*` actually executes model turns rather than failing in 0ms.
    mock.queue_json_replies([bad_claim.clone(), bad_claim]);
    Cli::new(&bin, &sandbox)
        .args(["action", "hot-discover", "run", "d1"])
        .success()?;
    let ran = super::super::wait_for(&sandbox, "hot-discover", |row| {
        row["attempts"].as_u64().unwrap_or(0) >= 1 && row["active"].is_null()
    })?;
    stop(daemon);
    assert!(
        ran["app"]["requests"].as_u64().unwrap_or(0) >= 2,
        "hot hosted session must dispatch newly granted discoverer without restart: {ran}"
    );
    let discoverer_rt = wf_discover
        .manifest
        .agent_bindings
        .get("discoverer")
        .unwrap();
    assert!(
        ran["app"]["charges"]
            .as_array()
            .unwrap()
            .iter()
            .all(|c| c["role"].as_str() == Some(discoverer_rt.as_str())),
        "{ran}"
    );
    Ok(())
}
