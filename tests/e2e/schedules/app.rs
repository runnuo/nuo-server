use super::{ANSWER, inspect, seed_parent, wait_success};
use crate::{
    server_binary, start, stop,
    support::{Cli, MockProvider, Result, Sandbox, binary_path},
};
use serde_json::{Value, json};

#[test]
#[ignore = "requires NUO_TEST_REVIEW_APP"]
fn installed_review_survives_revocation_without_replay() -> Result<()> {
    let _serial = crate::support::serial();
    let path = std::env::var("NUO_TEST_REVIEW_APP")?;
    let mock = MockProvider::with_response(ANSWER)?;
    let sandbox = Sandbox::new()?;
    let bin = binary_path()?;
    let session = seed_parent(&sandbox, &mock, &bin)?;
    let bytes = Cli::new(&server_binary(), &sandbox)
        .args(["app", "install", &path])
        .success()?;
    let pkg: Value = serde_json::from_slice(&bytes.stdout)?;
    let sha = pkg["sha256"].as_str().unwrap();
    mock.queue_json_replies([
        json!({"approved":true,"reason":"ok"}),
        json!({"approved":false,"reason":"more tests"}),
    ]);
    sandbox.write_file(
        &sandbox.config_dir().join("server.toml"),
        format!(
            r#"
[collaboration]
spawn = ["explore"]
[[schedules]]
id="audit"
session="{session}"
role="explore"
prompt="review"
every_secs=60
max_runs=1
[schedules.app]
id="review"
sha256="{sha}"
state_version=1
max_tasks=2
"#
        ),
    )?;
    let daemon = start(&sandbox, &bin)?;
    let row = wait_success(&sandbox, "audit", "finished", 1)?;
    stop(daemon);
    assert_eq!(row["app"]["state"]["recommended"], false, "{row}");
    assert_eq!(row["app"]["tasks"], 2);
    assert_eq!(row["app"]["requests"], 2);
    Cli::new(&server_binary(), &sandbox)
        .args(["app", "uninstall", sha])
        .success()?;
    let daemon = start(&sandbox, &bin)?;
    let after = inspect(&sandbox, &["show", "audit"])?;
    stop(daemon);
    assert_eq!(after["app"], row["app"]);
    assert_eq!(after["attempts"], 1);
    Ok(())
}

#[test]
#[ignore = "requires NUO_TEST_REVIEW_APP"]
fn modified_app_is_refused_before_model_use() {
    let _serial = crate::support::serial();
    let path = std::env::var("NUO_TEST_REVIEW_APP").unwrap();
    let mock = MockProvider::with_response(ANSWER).unwrap();
    let sandbox = Sandbox::new().unwrap();
    let bin = binary_path().unwrap();
    let session = seed_parent(&sandbox, &mock, &bin).unwrap();
    let bytes = Cli::new(&server_binary(), &sandbox)
        .args(["app", "install", &path])
        .success()
        .unwrap();
    let pkg: Value = serde_json::from_slice(&bytes.stdout).unwrap();
    let sha = pkg["sha256"].as_str().unwrap();
    let module = sandbox.config_dir().join("apps").join(sha).join("app.wasm");
    assert!(module.is_file());
    std::fs::write(module, b"invalid").unwrap();
    sandbox
        .write_file(
            &sandbox.config_dir().join("server.toml"),
            format!(
                r#"
[[schedules]]
id="tamper"
session="{session}"
role="explore"
prompt="review"
every_secs=60
max_runs=1
[schedules.app]
id="review"
sha256="{sha}"
state_version=1
max_tasks=2
"#
            ),
        )
        .unwrap();
    let prior = super::streamed(&mock).len();
    let daemon = start(&sandbox, &bin).unwrap();
    let row = super::wait_for(&sandbox, "tamper", |r| r["state"] == "finished").unwrap();
    stop(daemon);
    assert_eq!(row["last_outcome"], "failed", "{row}");
    assert_eq!(row["app"]["tasks"], 0);
    assert_eq!(super::streamed(&mock).len(), prior);
}

#[test]
#[ignore = "requires NUO_TEST_SCOUT_APP"]
fn scout_ignores_unrelated_change_without_dispatch() -> Result<()> {
    let _serial = crate::support::serial();
    let path = format!("{}/workflows/scout", std::env::var("NUO_TEST_SCOUT_APP")?);
    let mock = MockProvider::with_response(ANSWER)?;
    let sandbox = Sandbox::new()?;
    let bin = binary_path()?;
    let session = seed_parent(&sandbox, &mock, &bin)?;
    let bytes = Cli::new(&server_binary(), &sandbox)
        .args(["app", "install", &path])
        .success()?;
    let pkg: Value = serde_json::from_slice(&bytes.stdout)?;
    let sha = pkg["sha256"].as_str().unwrap();
    mock.queue_json_replies([json!({"findings":[{"key":"foreign","summary":"PRIVATE_CHANGE","url":"https://example.org/a","priority":"normal"}]})]);
    sandbox.write_file(&sandbox.config_dir().join("server.toml"),format!(r#"
[collaboration]
spawn=["scout","reviewer"]
[[schedules]]
id="upstream"
session="{session}"
role="scout"
prompt="survey"
at="2025-01-01T00:00:00Z"
tracking={{notify="off"}}
[[schedules]]
id="dependent"
session="{session}"
role="reviewer"
prompt="check"
on_change="upstream"
max_runs=1
[schedules.app]
id="scout"
sha256="{sha}"
state_version=1
delegates=["scout"]
max_tasks=3
[schedules.app.settings]
sources=[{{url="https://one.example/a",domain="a",publisher="one"}},{{url="https://two.example/b",domain="b",publisher="two"}}]
max_deferrals=1
ttl_secs=600
milestones=[{{key="version",question="which?",approved=true,through_cycle=4,weight=1}}]
"#))?;
    let daemon = start(&sandbox, &bin)?;
    let row = wait_success(&sandbox, "dependent", "finished", 1)?;
    let result = Cli::new(&bin, &sandbox)
        .args(["action", "--inspect", "dependent", "--json"])
        .success()?;
    let binding: Value = serde_json::from_slice(&result.stdout)?;
    assert_eq!(binding["runtime"]["usage"]["tasks"], 0);
    assert_eq!(binding["runtime"]["last_outcome"], "succeeded");
    assert!(!binding.to_string().contains("PRIVATE_CHANGE"));
    assert!(!binding.to_string().contains("one.example"));
    stop(daemon);
    assert_eq!(row["app"]["tasks"], 0, "{row}");
    assert!(!row.to_string().contains("PRIVATE_CHANGE"));
    Ok(())
}

#[test]
#[ignore = "requires NUO_TEST_SCOUT_APP and Python 3.11"]
fn paused_patrol_migrates_without_inheriting_work_or_rewriting_history() -> Result<()> {
    let _serial = crate::support::serial();
    let package = std::path::PathBuf::from(std::env::var("NUO_TEST_SCOUT_APP")?).canonicalize()?;
    let mock = MockProvider::with_response(ANSWER)?;
    let sandbox = Sandbox::new()?;
    let bin = binary_path()?;
    let session = seed_parent(&sandbox, &mock, &bin)?;
    let server = server_binary();
    let installed = Cli::new(&server, &sandbox)
        .args(["app", "install"])
        .arg(package.join("workflows/scout"))
        .success()?;
    let metadata: Value = serde_json::from_slice(&installed.stdout)?;
    let digest = metadata["sha256"].as_str().unwrap();
    sandbox.write_file(
        &sandbox.config_dir().join("roles/reviewer/role.toml"),
        std::fs::read_to_string(package.join("agents/reviewer/agent.toml"))?,
    )?;
    let path = sandbox.config_dir().join("server.toml");
    let legacy = format!(
        r#"
[collaboration]
spawn=["scout","reviewer"]
[[schedules]]
id="legacy"
session="{session}"
role="reviewer"
prompt="Survey"
every_secs=600
max_runs=9
tracking={{notify="all"}}
[schedules.team]
scouts=[{{domain="one",role="scout"}},{{domain="two",role="scout"}}]
[schedules.team.patrol]
runs_per_cycle=3
recheck_after_secs=600
"#
    );
    sandbox.write_file(&path, &legacy)?;
    let answer = json!({"findings":[],"leads":[]});
    mock.queue_json_replies([answer.clone(), answer, json!({"report":"COMPLETE"})]);
    let daemon = start(&sandbox, &bin)?;
    wait_success(&sandbox, "legacy", "waiting", 3)?;
    stop(daemon);
    let paused = legacy.replace("max_runs=9", "max_runs=9\nenabled=false");
    sandbox.write_file(&path, &paused)?;
    let before = inspect(&sandbox, &["snapshot", "legacy"])?;
    let archive = sandbox.home().join("before.json");
    let receipt = sandbox.home().join("migration.json");
    let python = std::path::Path::new("python3");
    let run = |name: &str| {
        Cli::new(python, &sandbox)
            .arg("-B")
            .arg(package.join(name))
            .arg("--server")
            .arg(&server)
    };
    run("snapshot.py")
        .args(["capture", "legacy"])
        .arg(&archive)
        .success()?;
    let output = run("migrate.py")
        .arg(&path)
        .args(["legacy", "replacement", digest, "Survey", "--snapshot"])
        .arg(&archive)
        .arg("--receipt")
        .arg(&receipt)
        .args([
            "--page",
            "one=https://one.example/a",
            "--page",
            "two=https://two.example/b",
            "--publisher",
            "one=first",
            "--publisher",
            "two=second",
        ])
        .success()?;
    let draft = String::from_utf8(output.stdout)?;
    sandbox.write_file(&path, format!("{paused}\n{draft}"))?;
    assert_eq!(
        inspect(&sandbox, &["show", "replacement"])?["state"],
        "paused"
    );
    sandbox.write_file(
        &path,
        format!(
            "{paused}\n{}",
            draft.replace("enabled = false", "enabled = true")
        ),
    )?;
    let daemon = start(&sandbox, &bin)?;
    let row = wait_success(&sandbox, "replacement", "finished", 1)?;
    stop(daemon);
    assert_eq!(row["app"]["tasks"], 0);
    assert_eq!(row["app"]["checks"], 0);
    sandbox.write_file(&path, format!("{paused}\n{draft}"))?;
    let after = run("reconcile.py").arg(&archive).arg(&receipt).success()?;
    let result: Value = serde_json::from_slice(&after.stdout)?;
    assert_eq!(result["replacement_cost_nano_usd"], 0);
    assert_eq!(inspect(&sandbox, &["snapshot", "legacy"])?, before);
    sandbox.write_file(&path, format!("{legacy}\n{draft}"))?;
    let daemon = start(&sandbox, &bin)?;
    wait_success(&sandbox, "legacy", "waiting", 3)?;
    stop(daemon);
    sandbox.write_file(&path, format!("{paused}\n{draft}"))?;
    assert_eq!(inspect(&sandbox, &["snapshot", "legacy"])?, before);
    Ok(())
}

#[test]
#[ignore = "requires NUO_TEST_REVIEW_APP"]
fn installed_package_drives_cli_actions_and_revocation() -> Result<()> {
    let _serial = crate::support::serial();
    let package = std::env::var("NUO_TEST_REVIEW_APP")?;
    let mock = MockProvider::with_response(ANSWER)?;
    let sandbox = Sandbox::new()?;
    let bin = binary_path()?;
    let server = server_binary();
    let session = seed_parent(&sandbox, &mock, &bin)?;
    let daemon = start(&sandbox, &bin)?;
    let out = Cli::new(&server, &sandbox)
        .args(["plugin", "install", &package, "--json"])
        .success()?;
    let receipt: Value = serde_json::from_slice(&out.stdout)?;
    let digest = receipt["inventory"]["bundles"][0]["digest"]
        .as_str()
        .ok_or("missing revision")?;
    stop(daemon);
    mock.queue_json_replies([
        json!({"approved":true,"reason":"ok"}),
        json!({"approved":true,"reason":"ok"}),
    ]);
    sandbox.write_file(
        &sandbox.config_dir().join("server.toml"),
        format!(
            r#"
[collaboration]
spawn=["explore"]
[[schedules]]
id="audit"
session="{session}"
role="explore"
prompt="check"
on_event="audit-event"
max_runs=1
[schedules.app]
id="review"
remote_actions=["status"]
sha256="{digest}"
state_version=1
max_tasks=2
"#
        ),
    )?;
    let daemon = start(&sandbox, &bin)?;
    let discovery: Value = serde_json::from_slice(&std::fs::read(sandbox.discovery_path())?)?;
    let url = format!("ws://127.0.0.1:{}", discovery["port"]);
    let remote = sandbox
        .command(&bin)
        .args(["action", "--remote", &url, "list", "--json"])
        .env(
            "NUO_TOKEN",
            discovery["token"]
                .as_str()
                .ok_or("expected authenticated test daemon")?,
        )
        .output()?;
    assert!(
        remote.status.success(),
        "{}",
        String::from_utf8_lossy(&remote.stderr)
    );
    let shared: Vec<nuo_protocol::plugin::bundle::Binding> =
        serde_json::from_slice(&remote.stdout)?;
    assert_eq!(shared.len(), 1);
    assert!(shared[0].runtime.is_none());
    assert!(!shared[0].can_trigger);
    assert!(!String::from_utf8_lossy(&remote.stdout).contains("\"runtime\""));
    let description = receipt["inventory"]["bundles"][0]["manifest"]["description"]
        .as_str()
        .ok_or("missing installed extension description")?;
    assert_eq!(
        shared[0].revision.manifest.description.as_deref(),
        Some(description)
    );
    let list = Cli::new(&bin, &sandbox)
        .args(["action", "list"])
        .success()?;
    assert!(String::from_utf8(list.stdout)?.contains(description));
    assert_eq!(
        shared[0]
            .available()
            .map(|a| a.id.as_str())
            .collect::<Vec<_>>(),
        ["status"]
    );
    let draft = Cli::new(&server, &sandbox)
        .args(["plugin", "draft", digest, "other", &session])
        .success()?;
    let text = String::from_utf8(draft.stdout)?;
    assert!(
        text.contains(digest)
            && text.contains("enabled = false")
            && !text.contains("collaboration")
    );
    let catalog = Cli::new(&bin, &sandbox)
        .args(["action", "list", "--json"])
        .success()?;
    let bindings: Vec<nuo_protocol::plugin::bundle::Binding> =
        serde_json::from_slice(&catalog.stdout)?;
    assert_eq!(bindings[0].available().count(), 3);
    assert_eq!(
        bindings[0].runtime.as_ref().unwrap().signal_pending,
        Some(false)
    );
    let status = Cli::new(&bin, &sandbox)
        .args(["action", "audit", "status"])
        .success()?;
    assert!(String::from_utf8(status.stdout)?.contains("watching"));
    Cli::new(&bin, &sandbox)
        .args(["action", "audit", "run", "test-request"])
        .success()?;
    wait_success(&sandbox, "audit", "finished", 1)?;
    let result = Cli::new(&bin, &sandbox)
        .args(["action", "--inspect", "audit", "--json"])
        .success()?;
    let binding: Value = serde_json::from_slice(&result.stdout)?;
    assert_eq!(binding["can_trigger"], false);
    assert_eq!(binding["runtime"]["state"], "finished");
    assert_eq!(binding["runtime"]["readiness"]["parent"], "hosted");
    assert_eq!(binding["runtime"]["readiness"]["issues"], json!([]));
    assert_eq!(binding["runtime"]["usage"]["requests"], 2);
    assert_eq!(
        binding["runtime"]["usage"]["recent_tasks"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert!(!binding.to_string().contains(&session));
    assert!(!binding.to_string().contains("approved"));
    let report = Cli::new(&bin, &sandbox)
        .args(["action", "audit", "report", "--json"])
        .success()?;
    let view: nuo_protocol::plugin::bundle::UiView = serde_json::from_slice(&report.stdout)?;
    assert!(!view.fallback.is_empty() && view.fallback != "No completed run");
    // Raising the cap allows another event, but the prior cooldown survives.
    stop(daemon);
    let config = sandbox.config_dir().join("server.toml");
    let updated = std::fs::read_to_string(&config)?.replace("max_runs=1", "max_runs=2");
    sandbox.write_file(&config, updated)?;
    let daemon = start(&sandbox, &bin)?;
    for expected in ["Run requested", "Event already received"] {
        let reply = Cli::new(&bin, &sandbox)
            .args(["action", "audit", "run", "second-request"])
            .success()?;
        assert!(String::from_utf8(reply.stdout)?.contains(expected));
    }
    let result = Cli::new(&bin, &sandbox)
        .args(["action", "--inspect", "audit", "--json"])
        .success()?;
    let binding: Value = serde_json::from_slice(&result.stdout)?;
    assert_eq!(binding["runtime"]["signal_pending"], true);
    assert!(binding["runtime"]["eligible_at"].is_string());
    assert_eq!(binding["runtime"]["attempts"], 1);
    assert!(!binding.to_string().contains("second-request"));
    Cli::new(&server, &sandbox)
        .args(["plugin", "uninstall", "revision", digest])
        .success()?;
    let gone = Cli::new(&bin, &sandbox)
        .args(["action", "audit", "status"])
        .output()?;
    assert!(!gone.status.success());
    assert_eq!(inspect(&sandbox, &["show", "audit"])?["attempts"], 1);
    stop(daemon);
    Ok(())
}

#[test]
fn native_strategies_use_the_same_metered_delegation_path() -> Result<()> {
    let _serial = crate::support::serial();
    for strategy in ["pipeline", "parallel"] {
        let mock = MockProvider::with_response(ANSWER)?;
        let sandbox = Sandbox::new()?;
        let bin = binary_path()?;
        let session = seed_parent(&sandbox, &mock, &bin)?;
        let source = sandbox.workspace().join("pair");
        std::fs::create_dir_all(&source)?;
        sandbox.write_file(
            &source.join("plugin.toml"),
            format!(
                r#"
schema_version=1
id="pair"
name="Pair"
version="1.0.0"
description="Run two agents"
[orchestration]
strategy="{strategy}"
abi=2
agents=["explore","scout"]
state_version=1
[[actions]]
id="report"
title="Report"
operation="report"
"#
            ),
        )?;
        let output = Cli::new(&server_binary(), &sandbox)
            .args(["app", "install"])
            .arg(&source)
            .success()?;
        let metadata: Value = serde_json::from_slice(&output.stdout)?;
        let digest = metadata["sha256"].as_str().unwrap();
        sandbox.write_file(
            &sandbox.config_dir().join("server.toml"),
            format!(
                r#"
[collaboration]
spawn=["explore","scout"]
[[schedules]]
id="pair"
session="{session}"
agent="explore"
prompt="review"
every_secs=60
max_runs=1
[schedules.app]
id="pair"
sha256="{digest}"
state_version=1
max_tasks=2
delegates=["scout"]
"#
            ),
        )?;
        let daemon = start(&sandbox, &bin)?;
        let row = wait_success(&sandbox, "pair", "finished", 1)?;
        stop(daemon);
        assert_eq!(row["app"]["tasks"], 2, "{strategy}: {row}");
        assert_eq!(row["app"]["requests"], 2);
        let report = row["history"][0]["detail"].as_str().unwrap();
        assert!(report.contains(ANSWER), "{strategy}: {report}");
        if strategy == "parallel" {
            assert!(report.find("explore").unwrap() < report.find("scout").unwrap());
        }
    }
    Ok(())
}

#[test]
#[ignore = "requires NUO_TEST_REVIEW_APP"]
fn stalled_workflow_times_out_and_restart_respects_backoff() -> Result<()> {
    let _serial = crate::support::serial();
    let mock = MockProvider::with_response(ANSWER)?;
    let sandbox = Sandbox::new()?;
    let bin = binary_path()?;
    let session = seed_parent(&sandbox, &mock, &bin)?;
    let path = std::env::var("NUO_TEST_REVIEW_APP")?;
    let install = Cli::new(&server_binary(), &sandbox)
        .args(["app", "install", &path])
        .success()?;
    let pkg: Value = serde_json::from_slice(&install.stdout)?;
    let sha = pkg["sha256"].as_str().unwrap();
    sandbox.write_file(
        &sandbox.config_dir().join("server.toml"),
        format!(
            r#"
[collaboration]
spawn=["explore"]
[[schedules]]
id="bounded"
session="{session}"
role="explore"
prompt="BOUNDED_REVIEW"
every_secs=60
timeout_secs=30
max_runs=3
[schedules.app]
id="review"
sha256="{sha}"
state_version=1
max_tasks=2
cycle_timeout_secs=3
failure_backoff_secs=120
"#
        ),
    )?;
    let pending = mock.hold_request("BOUNDED_REVIEW");
    let daemon = start(&sandbox, &bin)?;
    let held = pending.recv_timeout(std::time::Duration::from_secs(10))?;
    let row = super::wait_for(&sandbox, "bounded", |r| {
        r["state"] == "waiting" && r["attempts"] == 1
    })?;
    assert_eq!(row["last_outcome"], "timed_out", "{row}");
    assert!(row["app"]["pending"].is_null());
    assert!(row["app"]["state"].is_null());
    assert_eq!(row["backoff_until"], row["next_due"]);
    assert!(row["backoff_until"].is_string());
    let charges = row["app"]["charges"].as_array().unwrap();
    assert!(
        charges
            .iter()
            .any(|c| c["outcome"] == "timed_out" && c["elapsed_ms"].is_u64()),
        "{row}"
    );
    stop(daemon);
    drop(held);
    let daemon = start(&sandbox, &bin)?;
    let after = inspect(&sandbox, &["show", "bounded"])?;
    let result = Cli::new(&bin, &sandbox)
        .args(["action", "--inspect", "bounded", "--json"])
        .success()?;
    let binding: Value = serde_json::from_slice(&result.stdout)?;
    let runtime = &binding["runtime"];
    assert_eq!(runtime["backoff_until"], row["next_due"]);
    assert_eq!(runtime["eligible_at"], row["next_due"]);
    assert_eq!(runtime["last_outcome"], "timed_out");
    let recent = runtime["usage"]["recent_tasks"].as_array().unwrap();
    assert_eq!(recent.len(), charges.len());
    for (sample, charge) in recent.iter().zip(charges.iter().rev()) {
        assert_eq!(sample["task"], charge["task"]);
        assert_eq!(sample["outcome"], charge["outcome"]);
        assert_eq!(sample["elapsed_ms"], charge["elapsed_ms"]);
    }
    assert!(!binding.to_string().contains("BOUNDED_REVIEW"));
    let text = Cli::new(&bin, &sandbox)
        .args(["action", "--inspect", "bounded"])
        .success()?;
    let text = String::from_utf8(text.stdout)?;
    assert!(
        text.contains("timed out")
            && text.contains("backoff until")
            && !text.contains("Request a new run")
    );
    stop(daemon);
    assert_eq!(after["attempts"], 1);
    assert_eq!(after["next_due"], row["next_due"]);
    assert_eq!(after["app"], row["app"]);
    Ok(())
}

mod clients;
mod form;
mod management;
mod migration;
mod multi_model;
mod readiness;
mod revision;
mod setup;
mod waiting;
