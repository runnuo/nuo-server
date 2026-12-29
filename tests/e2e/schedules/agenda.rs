//! A report may propose a research question. Owner decisions take effect
//! only when the patrol claims its next cycle.
use super::{ANSWER, PROBE, check_evidence, inspect, seed_parent, streamed, wait_success};
use crate::{
    server_binary, start, stop,
    support::{Cli, MockProvider, Result, Sandbox},
};
use serde_json::json;
use std::time::Duration;

const QUESTION: &str = "How does the compiler change affect the new build format?";

fn plan(sandbox: &Sandbox, session: &str, enabled: bool) -> Result<()> {
    sandbox.write_file(
        &sandbox.config_dir().join("server.toml"),
        format!(
            r#"
[collaboration]
spawn = ["explore", "skill"]

[[schedules]]
id = "research"
enabled = {enabled}
session = "{session}"
role = "skill"
prompt = "Review the latest release and its build changes."
every_secs = 120
max_runs = 10
tracking = {{ notify = "all" }}

[schedules.team]
scouts = [{{domain = "compiler", role = "explore"}}, {{domain = "tools", role = "explore"}}]

[schedules.team.patrol]
runs_per_cycle = 5
recheck_after_secs = 3600

[schedules.team.patrol.planning]
min_interval_secs = 60
max_interval_secs = 240

[schedules.team.exploration]

[schedules.team.agenda]

[[schedules]]
id = "probe"
session = "{session}"
role = "explore"
prompt = "{PROBE}"
on_event = "checkpoint"
"#
        ),
    )
}

fn must_fail(sandbox: &Sandbox, reference: &str, action: &str) -> Result<()> {
    let result = Cli::new(&server_binary(), sandbox)
        .args(["schedule", "agenda", "research", reference, action])
        .timeout(Duration::from_secs(5))
        .output()?;
    assert!(
        !result.status.success(),
        "accepted {action} for {reference}"
    );
    Ok(())
}

#[test]
fn agenda_decisions_survive_restart_without_dispatching_a_proposed_question() -> Result<()> {
    let _serial = crate::support::serial();
    let sandbox = Sandbox::new()?;
    let mock = MockProvider::with_response(ANSWER)?;
    let bin = crate::support::binary_path()?;
    let session = seed_parent(&sandbox, &mock, &bin)?;
    plan(&sandbox, &session, true)?;
    let survey = json!({"findings":[
        {"key":"a","summary":"COMPILER_CHANGE","url":"https://compiler.example/release","priority":"normal"},
        {"key":"b","summary":"BUILD_FORMAT","url":"https://tools.example/format","priority":"normal"}
    ], "leads":[]});
    mock.queue_json_replies([
        survey.clone(),
        survey,
        json!({"report":"AGENDA_REPORT","agenda":[{"question":QUESTION,"keys":["a","b"]}]}),
    ]);
    let daemon = start(&sandbox, &bin)?;
    let first = wait_success(&sandbox, "research", "waiting", 3)?;
    stop(daemon);
    let team = &first["team"];
    assert_eq!(team["completion"]["report"], "AGENDA_REPORT");
    assert_eq!(team["usage"]["requests"], 3);
    assert_eq!(team["remaining"], 7);
    let initial = streamed(&mock);
    assert_eq!(initial.len(), 4, "expected parent, two surveys and report");
    for survey in &initial[1..3] {
        assert!(
            survey["messages"]
                .to_string()
                .contains("independent first survey")
        );
    }
    let report = initial[3]["messages"].to_string();
    check_evidence(&report, "COMPILER_CHANGE");
    check_evidence(&report, "BUILD_FORMAT");
    assert!(report.contains("agenda"));

    let preview = || inspect(&sandbox, &["agenda", "research"]);
    let proposed = preview()?;
    assert_eq!(proposed["id"], "research");
    assert_eq!(proposed["attempt"], 3);
    assert_eq!(proposed["open"], true);
    assert_eq!(proposed["items"].as_array().unwrap().len(), 1);
    let item = &proposed["items"][0];
    assert!(item["id"].as_str().is_some_and(|id| !id.is_empty()));
    assert_eq!(item["question"], QUESTION);
    assert_eq!(item["keys"], json!(["a", "b"]));
    assert_eq!(item["status"], "proposed");
    assert_eq!(item["automatic"], false);
    assert_eq!(item["will_start"], false);
    assert!(item["pending"].is_null());
    let reference = item["reference"]
        .as_str()
        .ok_or("missing agenda reference")?;
    assert_eq!(reference.len(), 64);
    assert!(
        reference
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    );
    let decide = |action: &str| inspect(&sandbox, &["agenda", "research", reference, action]);
    let approved = decide("approve")?;
    assert_eq!(approved["items"][0]["pending"], "approve");
    assert_eq!(approved["items"][0]["will_start"], true);
    assert_eq!(approved["items"][0]["status"], "proposed");
    assert_eq!(decide("approve")?, approved);
    let mut unknown = reference.to_owned();
    unknown.replace_range(..1, if reference.starts_with('0') { "1" } else { "0" });
    must_fail(&sandbox, &unknown, "reject")?;
    must_fail(&sandbox, &reference[..12], "approve")?;
    must_fail(&sandbox, reference, "stop")?;
    must_fail(&sandbox, reference, "unknown")?;
    assert_eq!(preview()?, approved);

    // A separate event proves the daemon is live while the patrol stays paused.
    plan(&sandbox, &session, false)?;
    inspect(&sandbox, &["emit", "checkpoint", "restart"])?;
    let daemon = start(&sandbox, &bin)?;
    wait_success(&sandbox, "probe", "watching", 1)?;
    assert_eq!(preview()?, approved);
    assert_eq!(decide("clear")?, proposed);
    let rejected = decide("reject")?;
    assert_eq!(rejected["items"][0]["pending"], "reject");
    assert_eq!(rejected["items"][0]["will_start"], false);
    assert_eq!(decide("reject")?, rejected);
    stop(daemon);

    assert_eq!(preview()?, rejected);
    let paused = inspect(&sandbox, &["show", "research"])?;
    assert_eq!(paused["state"], "paused");
    assert_eq!(paused["attempts"], 3);
    assert_eq!(paused["team"]["usage"], team["usage"]);
    assert_eq!(paused["team"]["knowledge"], team["knowledge"]);
    let calls = streamed(&mock);
    assert_eq!(calls.len(), 5);
    let checkpoint = calls[4]["messages"].to_string();
    assert!(checkpoint.contains(PROBE));
    assert!(!checkpoint.contains(QUESTION) && !checkpoint.contains("AGENDA_REPORT"));
    Ok(())
}
