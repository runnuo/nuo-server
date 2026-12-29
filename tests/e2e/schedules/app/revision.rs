//! Upgrade, rollback and retained history for standalone and activated workflows.
use super::*;

#[test]
#[ignore = "requires NUO_TEST_SCOUT_APP"]
fn scout_revision_switch_keeps_checkpoint_and_rechecks_rollback() -> Result<()> {
    let _serial = crate::support::serial();
    let mock = MockProvider::with_response(ANSWER)?;
    let sandbox = Sandbox::new()?;
    let bin = binary_path()?;
    let session = seed_parent(&sandbox, &mock, &bin)?;
    let server = server_binary();
    let source =
        std::path::PathBuf::from(std::env::var("NUO_TEST_SCOUT_APP")?).join("workflows/scout");
    let dir = sandbox.workspace().join("release");
    std::fs::create_dir_all(&dir)?;
    std::fs::copy(source.join("app.wasm"), dir.join("app.wasm"))?;
    let manifest = std::fs::read_to_string(source.join("plugin.toml"))?;
    let example = std::fs::read_to_string(source.join("example.toml"))?;
    let install = |spec: &str, preset: &str| -> Result<String> {
        sandbox.write_file(&dir.join("plugin.toml"), spec)?;
        sandbox.write_file(&dir.join("example.toml"), preset)?;
        let out = Cli::new(&server, &sandbox)
            .args(["app", "install"])
            .arg(&dir)
            .success()?;
        let response: Value = serde_json::from_slice(&out.stdout)?;
        Ok(response["sha256"].as_str().unwrap().to_owned())
    };
    let old = install(&manifest, &example)?;
    let new = install(&format!("{manifest}\n# subsequent release\n"), &example)?;
    let incompatible = install(
        &manifest.replace("state_version = 1", "state_version = 2"),
        &example.replace("state_version = 1", "state_version = 2"),
    )?;
    let changed = install(
        &manifest.replace("operation = \"status\"", "operation = \"report\""),
        &example,
    )?;
    let path = sandbox.config_dir().join("server.toml");
    let paused = format!(
        r#"# keep {old}
[collaboration]
spawn=["scout","reviewer"]
[[schedules]]
id="patrol"
enabled=false
session="{session}"
role="reviewer"
prompt="PRIVATE_OBJECTIVE"
on_event="poll"
cooldown_secs=1
max_runs=4
[schedules.app]
id="scout"
sha256="{old}" # preserve comment
state_version=1
delegates=["scout"]
remote_actions=["status"]
max_tasks=3
[schedules.app.settings]
sources=[{{url="https://one.example/a",domain="a",publisher="one"}}]
max_deferrals=1
ttl_secs=600
milestones=[{{key="version",question="which?",approved=false,through_cycle=4,weight=1}}]
"#
    );
    let run = |text: &str, n: u64| -> Result<Value> {
        sandbox.write_file(&path, text.replace("enabled=false", "enabled=true"))?;
        let daemon = start(&sandbox, &bin)?;
        Cli::new(&bin, &sandbox)
            .args(["action", "patrol", "run", &format!("request-{n}")])
            .success()?;
        let row = wait_success(&sandbox, "patrol", "watching", n)?;
        stop(daemon);
        sandbox.write_file(&path, text)?;
        Ok(row)
    };
    let before = run(&paused, 1)?;
    assert_eq!(before["app"]["revision"], old);
    let switch = |from: &str, to: &str| {
        Cli::new(&server, &sandbox).args(["plugin", "switch", "patrol", from, to])
    };
    let preview = switch(&old, &new).success()?;
    let receipt: Value = serde_json::from_slice(&preview.stdout)?;
    assert_eq!(receipt["applied"], false);
    assert_eq!(receipt["first_action"], "commit");
    assert!(!receipt.to_string().contains("PRIVATE_OBJECTIVE"));
    let daemon = start(&sandbox, &bin)?;
    let refused = Cli::new(&bin, &sandbox)
        .args([
            "action",
            "--manage",
            "patrol",
            "edit",
            "--set",
            "plan.prompt=different",
        ])
        .output()?;
    assert!(!refused.status.success());
    assert!(String::from_utf8(refused.stderr)?.contains("candidate rejected"));
    assert!(!switch(&old, &new).arg("--apply").output()?.status.success());
    stop(daemon);
    for target in [&changed, &incompatible] {
        assert!(
            !switch(&old, target)
                .arg("--apply")
                .output()?
                .status
                .success()
        );
    }
    assert_eq!(std::fs::read_to_string(&path)?, paused);
    sandbox.write_file(&path, paused.replace("PRIVATE_OBJECTIVE", "different"))?;
    let refused = switch(&old, &new).arg("--apply").output()?;
    assert!(!refused.status.success());
    assert!(String::from_utf8(refused.stderr)?.contains("candidate rejected"));
    sandbox.write_file(&path, &paused)?;
    switch(&old, &new).arg("--apply").success()?;
    assert!(!switch(&old, &new).arg("--apply").output()?.status.success());
    let upgraded = paused.replace(&format!("sha256=\"{old}\""), &format!("sha256=\"{new}\""));
    assert_eq!(std::fs::read_to_string(&path)?, upgraded);
    assert_eq!(
        inspect(&sandbox, &["show", "patrol"])?["app"],
        before["app"]
    );
    let after = run(&upgraded, 2)?;
    assert_eq!(after["app"]["revision"], new);
    switch(&new, &old).arg("--apply").success()?;
    assert_eq!(std::fs::read_to_string(&path)?, paused);
    assert_eq!(inspect(&sandbox, &["show", "patrol"])?["app"], after["app"]);
    let restored = run(&paused, 3)?;
    assert_eq!(restored["app"]["revision"], old);
    Cli::new(&server, &sandbox)
        .args(["app", "uninstall", &new])
        .success()?;
    let retained = inspect(&sandbox, &["show", "patrol"])?;
    assert_eq!(retained["history"], restored["history"]);
    assert_eq!(retained["app"], restored["app"]);
    Ok(())
}

#[test]
#[ignore = "requires NUO_TEST_SCOUT_APP and NUO_TEST_WEB_PACKAGE"]
fn activated_scout_switch_rebinds_only_preapproved_agents() -> Result<()> {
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
    let source = std::env::var("NUO_TEST_SCOUT_APP")?;
    plugin(&["pack", &source, "--out", "dist"])?;
    let activate = |dir: &str| -> Result<nuo_protocol::plugin::bundle::Revision> {
        let result: Value = serde_json::from_slice(&plugin(&["check", dir])?)?;
        let digest = result["digest"].as_str().unwrap();
        plugin(&["install", dir])?;
        for (group, name) in [
            ("agents", "scout"),
            ("agents", "reviewer"),
            ("workflows", "scout"),
        ] {
            plugin(&["activate", digest, group, name])?;
        }
        let inventory: nuo_protocol::PluginInventory =
            serde_json::from_slice(&plugin(&["list", "--json"])?)?;
        Ok(inventory
            .bundles
            .into_iter()
            .find(|r| r.manifest.origin.as_ref().unwrap().revision == digest)
            .unwrap())
    };
    let old = activate(&source)?;
    let manifest = sandbox
        .workspace()
        .join("dist/scout/agents/scout/agent.toml");
    sandbox.write_file(
        &manifest,
        format!("{}\n# second release", std::fs::read_to_string(&manifest)?),
    )?;
    let new = activate("dist/scout")?;
    stop(daemon);
    let a = &old.manifest.agent_bindings;
    let b = &new.manifest.agent_bindings;
    assert_ne!(a, b);
    let path = sandbox.config_dir().join("server.toml");
    let grants = serde_json::to_string(&a.values().chain(b.values()).collect::<Vec<_>>())?;
    let original = format!(
        r#"
[collaboration]
spawn={grants}
[[schedules]]
id="audit"
enabled=false
session="{session}"
agent="{}"
prompt="audit"
on_event="check"
cooldown_secs=1
max_runs=4
[schedules.app]
id="scout"
sha256="{}"
state_version=1
delegates=["{}"]
max_tasks=3
[schedules.app.settings]
sources=[{{url="https://one.example/a",domain="a",publisher="one"}}]
max_deferrals=1
ttl_secs=600
milestones=[{{key="version",question="which?",approved=false,through_cycle=4,weight=1}}]
"#,
        a["reviewer"], old.digest, a["scout"]
    );
    let run = |config: &str, n: u64| -> Result<Value> {
        sandbox.write_file(&path, config.replace("enabled=false", "enabled=true"))?;
        let daemon = start(&sandbox, &bin)?;
        Cli::new(&bin, &sandbox)
            .args(["action", "audit", "run", &format!("run-{n}")])
            .success()?;
        let result = wait_success(&sandbox, "audit", "watching", n)?;
        stop(daemon);
        sandbox.write_file(&path, config)?;
        Ok(result)
    };
    let first = run(&original, 1)?;
    let switch = |from: &str, to: &str| {
        Cli::new(&server, &sandbox).args(["plugin", "switch", "audit", from, to, "--apply"])
    };
    let missing = original.replace(
        &grants,
        &serde_json::to_string(&a.values().collect::<Vec<_>>())?,
    );
    sandbox.write_file(&path, &missing)?;
    assert!(!switch(&old.digest, &new.digest).output()?.status.success());
    assert_eq!(std::fs::read_to_string(&path)?, missing);
    sandbox.write_file(&path, &original)?;
    switch(&old.digest, &new.digest).success()?;
    let updated = std::fs::read_to_string(&path)?;
    assert!(updated.contains(&format!("spawn={grants}")));
    assert!(updated.contains(&format!("agent=\"{}\"", b["reviewer"])));
    assert!(updated.contains(&format!("delegates=[\"{}\"]", b["scout"])));
    let paused = inspect(&sandbox, &["show", "audit"])?;
    assert_eq!(paused["state"], "paused");
    assert_eq!(paused["app"], first["app"]);
    // A different logical primary never inherits the saved checkpoint.
    let swapped = updated
        .replace(
            &format!("agent=\"{}\"", b["reviewer"]),
            &format!("agent=\"{}\"", b["scout"]),
        )
        .replace(
            &format!("delegates=[\"{}\"]", b["scout"]),
            &format!("delegates=[\"{}\"]", b["reviewer"]),
        );
    sandbox.write_file(&path, swapped)?;
    assert_eq!(inspect(&sandbox, &["show", "audit"])?["state"], "conflict");
    let second = run(&updated, 2)?;
    assert_eq!(second["app"]["revision"], new.digest);
    assert_eq!(second["role"], b["reviewer"]);
    switch(&new.digest, &old.digest).success()?;
    assert_eq!(std::fs::read_to_string(&path)?, original);
    assert_eq!(run(&original, 3)?["role"], a["reviewer"]);
    Ok(())
}
