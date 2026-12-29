//! Owner feedback stays pending until the next cycle claims its first survey.
use super::{
    ANSWER, PROBE, check_evidence, inspect, seed_parent, streamed, wait_success, write_patrol,
};
use crate::{
    server_binary, start, stop,
    support::{Cli, MockProvider, Result, Sandbox},
};
use serde_json::{Value, json};
use std::time::Duration;

fn finding<'a>(view: &'a Value, key: &str) -> &'a Value {
    view["findings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["key"] == key)
        .unwrap_or_else(|| panic!("missing {key} in {view}"))
}

fn reference(view: &Value, original: &Value) -> String {
    let entry = finding(view, original["key"].as_str().unwrap());
    assert_eq!(entry["summary"], original["summary"]);
    assert_eq!(entry["url"], original["url"]);
    assert!(entry["rating"].is_null() && entry["pending"].is_null());
    let id = entry["reference"].as_str().unwrap();
    assert_eq!(id.len(), 64);
    assert!(
        id.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    );
    id.to_owned()
}

fn reject(sandbox: &Sandbox, args: &[&str]) -> Result<()> {
    let result = Cli::new(&server_binary(), sandbox)
        .args(["schedule", "feedback", "patrol"])
        .args(args.iter().copied())
        .timeout(Duration::from_secs(5))
        .output()?;
    assert!(!result.status.success(), "unexpectedly accepted {args:?}");
    Ok(())
}

#[test]
fn feedback_survives_restart_and_can_be_cleared_while_paused() -> Result<()> {
    let _serial = crate::support::serial();
    let sandbox = Sandbox::new()?;
    let mock = MockProvider::with_response(ANSWER)?;
    let bin = crate::support::binary_path()?;
    let session = seed_parent(&sandbox, &mock, &bin)?;
    write_patrol(
        &sandbox,
        &session,
        "every_secs = 120",
        r#"recheck_after_secs = 3600
[schedules.team.patrol.planning]
min_interval_secs = 60
max_interval_secs = 240
learning = true"#,
    )?;
    let release = json!({"key":"release","summary":"RELEASE_CLAIM",
        "url":"https://example.org/release","priority":"high"});
    let build = json!({"key":"build","summary":"BUILD_CLAIM",
        "url":"https://example.org/build","priority":"normal"});
    let survey = json!({"findings":[release,build],"leads":[]});
    mock.queue_json_replies([
        survey.clone(),
        survey,
        json!({"report":"LEARNING_REPORT","proposals":[]}),
    ]);
    let daemon = start(&sandbox, &bin)?;
    let first = wait_success(&sandbox, "patrol", "waiting", 3)?;
    stop(daemon);
    assert_eq!(first["team"]["planning"]["interval_secs"], 60);
    assert_eq!(first["team"]["completion"]["report"], "LEARNING_REPORT");

    let feedback = |args: &[&str]| {
        let mut command = vec!["feedback", "patrol"];
        command.extend_from_slice(args);
        inspect(&sandbox, &command)
    };
    let initial = feedback(&[])?;
    assert_eq!(initial["id"], "patrol");
    assert_eq!(initial["attempt"], 3);
    assert_eq!(initial["open"], true);
    assert_eq!(initial["findings"].as_array().unwrap().len(), 2);
    let disputed = reference(&initial, &release);
    let useful = reference(&initial, &build);
    assert_ne!(disputed, useful);
    feedback(&[&disputed, "disputed"])?;
    let both = feedback(&[&useful, "useful"])?;
    assert_eq!(finding(&both, "release")["pending"], "disputed");
    assert_eq!(finding(&both, "build")["pending"], "useful");
    assert_eq!(feedback(&[&useful, "useful"])?, both);
    reject(&sandbox, &[&"0".repeat(64), "useful"])?;
    reject(&sandbox, &[&disputed[..12], "disputed"])?;
    reject(&sandbox, &[&useful, "unknown"])?;
    assert_eq!(feedback(&[])?, both);

    // A plan with a different objective cannot read or edit the saved ballot.
    let path = sandbox.config_dir().join("server.toml");
    let config = std::fs::read_to_string(&path)?;
    sandbox.write_file(&path, config.replace("PATROL_RESEARCH", "DIFFERENT_TASK"))?;
    assert_eq!(inspect(&sandbox, &["show", "patrol"])?["state"], "conflict");
    reject(&sandbox, &[])?;
    reject(&sandbox, &[&disputed, "clear"])?;

    // A live checkpoint confirms that the daemon actually restarted. Pausing
    // keeps the window open without moving the clock or editing the ledger.
    sandbox.write_file(
        &path,
        config.replace("every_secs = 120", "every_secs = 120\nenabled = false"),
    )?;
    let snapshot = inspect(&sandbox, &["snapshot", "patrol"])?;
    assert_eq!(snapshot["format"], "nuo.schedule.snapshot/1");
    assert_eq!(snapshot["plan"]["enabled"], false);
    assert_eq!(snapshot["decisions"]["feedback"][&disputed], "disputed");
    assert_eq!(snapshot["ledger"]["attempts"], 3);
    assert_eq!(snapshot["committed"]["scouts"].as_array().unwrap().len(), 2);
    assert_eq!(snapshot["committed"]["milestones"], json!([]));
    assert!(snapshot["committed"]["usage"]["incomplete"].is_boolean());
    inspect(&sandbox, &["emit", "checkpoint", "resume"])?;
    let daemon = start(&sandbox, &bin)?;
    wait_success(&sandbox, "probe", "watching", 1)?;
    assert_eq!(feedback(&[])?, both);
    assert_eq!(inspect(&sandbox, &["snapshot", "patrol"])?, snapshot);
    let cleared = feedback(&[&disputed, "clear"])?;
    assert!(finding(&cleared, "release")["pending"].is_null());
    assert_eq!(finding(&cleared, "build")["pending"], "useful");
    stop(daemon);
    assert_eq!(feedback(&[])?, cleared);
    let after = inspect(&sandbox, &["snapshot", "patrol"])?;
    assert_ne!(after["decisions"], snapshot["decisions"]);
    assert_eq!(after["ledger"], snapshot["ledger"]);
    let paused = inspect(&sandbox, &["show", "patrol"])?;
    assert_eq!(paused["state"], "paused");
    assert_eq!(paused["attempts"], 3);
    assert_eq!(paused["team"]["usage"], first["team"]["usage"]);
    assert_eq!(paused["team"]["knowledge"], first["team"]["knowledge"]);
    assert_eq!(paused["team"]["learning"]["ratings"], json!({}));
    let calls = streamed(&mock);
    assert_eq!(calls.len(), 5);
    let report = calls[3]["messages"].to_string();
    check_evidence(&report, "RELEASE_CLAIM");
    check_evidence(&report, "BUILD_CLAIM");
    let checkpoint = calls[4]["messages"].to_string();
    assert!(checkpoint.contains(PROBE));
    assert!(!checkpoint.contains("RELEASE_CLAIM") && !checkpoint.contains("BUILD_CLAIM"));
    Ok(())
}
