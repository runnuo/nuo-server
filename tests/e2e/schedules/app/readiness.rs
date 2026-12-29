//! A catalog refresh must reflect repairs without waking a dormant parent.
use super::*;

#[test]
#[ignore = "requires NUO_TEST_SCOUT_APP and NUO_TEST_WEB_PACKAGE"]
fn scout_readiness_tracks_grants_model_and_tool_admission_without_dispatch() -> Result<()> {
    let _serial = crate::support::serial();
    let sandbox = Sandbox::new()?;
    let mock = MockProvider::with_response(ANSWER)?;
    let bin = binary_path()?;
    let server = server_binary();
    let session = seed_parent(&sandbox, &mock, &bin)?;
    let root = std::path::PathBuf::from(std::env::var("NUO_TEST_SCOUT_APP")?);
    let install = Cli::new(&server, &sandbox)
        .args(["app", "install"])
        .arg(root.join("workflows/scout"))
        .success()?;
    let pkg: Value = serde_json::from_slice(&install.stdout)?;
    let sha = pkg["sha256"].as_str().unwrap();
    let config = sandbox.config_dir().join("server.toml");
    let text = format!(
        r#"
[collaboration]
spawn=["scout"]
[[schedules]]
id="survey"
enabled=false
session="{session}"
role="reviewer"
prompt="PRIVATE_SUBJECT"
every_secs=600
max_runs=5
[schedules.app]
id="scout"
state_version=1
sha256="{sha}"
delegates=["scout"]
max_tasks=3
"#
    );
    sandbox.write_file(&config, &text)?;
    let agent = sandbox.config_dir().join("roles/scout/role.toml");
    let definition = std::fs::read_to_string(root.join("agents/scout/agent.toml"))?;
    sandbox.write_file(&agent, &definition)?;
    let daemon = start(&sandbox, &bin)?;
    let requests = super::super::streamed(&mock).len();
    let read = || -> Result<Value> {
        let out = Cli::new(&bin, &sandbox)
            .args(["action", "--inspect", "survey", "--json"])
            .success()?;
        let b: Value = serde_json::from_slice(&out.stdout)?;
        assert_eq!(b["runtime"]["attempts"], 0);
        let check = &b["runtime"]["readiness"];
        assert_eq!(check["parent"], "saved", "{check}");
        for private in [&session[..], "PRIVATE_SUBJECT", "test-key", "localhost"] {
            assert!(!check.to_string().contains(private));
        }
        Ok(check.clone())
    };
    let first = read()?;
    assert_eq!(first["default_route"], "configured", "{first}");
    let issues = first["issues"].as_array().unwrap();
    assert!(
        issues.contains(&json!({"code":"spawn_grant","agent":"reviewer"})),
        "{first}"
    );
    assert!(
        issues.contains(&json!({"code":"agent_missing","agent":"reviewer"})),
        "{first}"
    );
    assert!(
        issues.contains(&json!({"code":"tool_missing","package":"web"})),
        "{first}"
    );
    let display = Cli::new(&bin, &sandbox)
        .args(["action", "--inspect", "survey"])
        .success()?;
    assert!(String::from_utf8(display.stdout)?.contains("Install or repair tool package web"));
    sandbox.write_file(
        &config,
        text.replace(
            "[\"scout\"]\n[[schedules]]",
            "[\"scout\",\"reviewer\"]\n[[schedules]]",
        ),
    )?;
    sandbox.write_file(
        &sandbox.config_dir().join("roles/reviewer/agent.toml"),
        std::fs::read(root.join("agents/reviewer/agent.toml"))?,
    )?;
    Cli::new(&server, &sandbox)
        .args(["plugin", "install", &std::env::var("NUO_TEST_WEB_PACKAGE")?])
        .success()?;
    let pending = read()?;
    assert!(
        pending["issues"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["code"] == "tool_admission"),
        "{pending}"
    );
    Cli::new(&server, &sandbox)
        .args(["plugin", "approve", "tool", "web"])
        .success()?;
    let repaired = read()?;
    assert_eq!(repaired["issues"], json!([]), "{repaired}");
    Cli::new(&server, &sandbox)
        .args(["plugin", "revoke", "tool", "web"])
        .success()?;
    let revoked = read()?;
    assert!(
        revoked["issues"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["code"] == "tool_admission" && i["admission"] == "revoked"),
        "{revoked}"
    );
    sandbox.write_file(&agent, definition.replace(">=0.0.1, <1", ">=999"))?;
    let drift = read()?;
    assert!(
        drift["issues"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["code"] == "tool_binding" && i["tool"] == "read_url"),
        "{drift}"
    );
    sandbox.write_file(
        &sandbox.state_dir().join("credentials.toml"),
        "[connections]\n",
    )?;
    assert_eq!(read()?["default_route"], "missing_credential");
    assert_eq!(super::super::streamed(&mock).len(), requests);
    stop(daemon);
    Ok(())
}
