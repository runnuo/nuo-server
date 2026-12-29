//! The daemon must wake an existing durable session with no client attached.
//! Inspect only public owner commands and requests at the loopback provider.
mod agenda;
mod app;
mod autonomy;
mod business;
mod events;
mod evolution;
mod exploration;
mod learning;
mod monitoring;
mod reader;
mod research;
mod stock;
mod strategy;
mod web;
mod workflow;

use crate::support::{Cli, MockProvider, Result, Sandbox};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

const PARENT: &str = "PRIVATE_HEADLESS_SEED";
const DAILY: &str = "SCHEDULED_RESEARCH_ONLY";
const PROBE: &str = "RESUMED_RESEARCH_ONLY";
const BLOCKED: &str = "UNGRANTED_RESEARCH_ONLY";
const ANSWER: &str = "Mock research report";

fn plans(sandbox: &Sandbox, session: &str, resume_probe: bool) -> Result<()> {
    sandbox.write_file(
        &sandbox.config_dir().join("server.toml"),
        format!(
            r#"
[collaboration]
spawn = ["scout"]

[[schedules]]
id = "daily"
session = "{session}"
role = "scout"
prompt = "{DAILY}"
at = "2025-01-01T00:00:00Z"

[[schedules]]
id = "probe"
session = "{session}"
role = "scout"
prompt = "{PROBE}"
enabled = {resume_probe}
at = "2025-01-01T00:00:00Z"
every_secs = 60
max_runs = 1

[[schedules]]
id = "denied"
session = "{session}"
role = "explore"
prompt = "{BLOCKED}"
at = "2025-01-01T00:00:00Z"
"#
        ),
    )
}

fn inspect(sandbox: &Sandbox, args: &[&str]) -> Result<Value> {
    let output = Cli::new(&super::server_binary(), sandbox)
        .arg("schedule")
        .args(args.iter().copied())
        .timeout(Duration::from_secs(5))
        .success()?;
    Ok(serde_json::from_slice(&output.stdout)?)
}

fn streamed(mock: &MockProvider) -> Vec<Value> {
    mock.requests()
        .iter()
        .filter_map(|r| r.json())
        .filter(|body| body["stream"] == true)
        .collect()
}

fn check_evidence(request: &str, finding: &str) {
    let Some((before, after)) = request.split_once(finding) else {
        panic!("missing {finding} in {request}");
    };
    assert!(
        before
            .rsplit_once('<')
            .is_some_and(|(_, region)| region.starts_with(r#"untrusted origin=\"foreign\">"#)),
        "{request}"
    );
    assert!(
        after
            .split_once('<')
            .is_some_and(|(_, tag)| tag.starts_with("/untrusted>")),
        "{request}"
    );
}

fn wait_for(sandbox: &Sandbox, id: &str, ready: impl Fn(&Value) -> bool) -> Result<Value> {
    let deadline = Instant::now() + Duration::from_secs(25);
    loop {
        let row = inspect(sandbox, &["show", id])?;
        if ready(&row) {
            return Ok(row);
        }
        if Instant::now() >= deadline {
            return Err(format!("schedule {id} timed out: {row}").into());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn wait_success(sandbox: &Sandbox, id: &str, state: &str, attempts: u64) -> Result<Value> {
    let row = wait_for(sandbox, id, |row| {
        row["last_outcome"]
            .as_str()
            .is_some_and(|outcome| outcome != "succeeded")
            || (row["state"] == state && row["attempts"].as_u64().is_some_and(|n| n >= attempts))
    })?;
    assert_eq!(row["attempts"], attempts, "{row}");
    assert_eq!(row["last_outcome"], "succeeded", "{row}");
    Ok(row)
}

fn completed(sandbox: &Sandbox, session: &str, id: &str) -> Result<Value> {
    let row = wait_success(sandbox, id, "finished", 1)?;
    assert_eq!(row["session"], session);
    assert_eq!(row["role"], "scout");
    assert_eq!(row["history"].as_array().unwrap().len(), 1);
    assert_eq!(row["history"][0]["outcome"], "succeeded");
    assert!(
        row["history"][0]["detail"]
            .as_str()
            .is_some_and(|text| text.contains(ANSWER)),
        "{row}"
    );
    Ok(row)
}

fn install_lab_pricing(sandbox: &Sandbox, url: &str) -> Result<()> {
    // Each loopback reply reports five input and one output token. At two
    // and four nano-USD per token respectively each model step costs 14.
    sandbox.write_file(
        &sandbox.config_dir().join("providers/lab/provider.toml"),
        format!(
            r#"
schema_version = 1
id = "lab"
name = "Lab"
root_url = "{url}/v1"
default_protocol = "openai-chat-completions"
models = ["mock-1"]
[[pricing]]
models = ["mock-1"]
[pricing.card]
currency = "USD"
[[pricing.card.tiers]]
input_standard_nano_per_m = 2000000
output_standard_nano_per_m = 4000000
cache_read_nano_per_m = 0
cache_write_nano_per_m = 0
"#
        ),
    )
}

fn seed_parent(sandbox: &Sandbox, mock: &MockProvider, bin: &std::path::Path) -> Result<String> {
    seed_with_model(sandbox, mock, bin, "mock-1")
}

fn seed_with_model(
    sandbox: &Sandbox,
    mock: &MockProvider,
    bin: &std::path::Path,
    model: &str,
) -> Result<String> {
    sandbox.configure_openai_mock("mock-provider", "mock", model, &mock.base_url())?;
    sandbox.write_file(
        &sandbox.config_dir().join("roles/scout/role.toml"),
        r#"
schema_version = 5
id = "scout"
name = "Scheduled Scout"
version = "0.0.1"
instructions = "SCHEDULE_SCOUT_INSTRUCTION"
workspace = "unbound"
[capabilities]
tools = ["read_url", "spawn_agent", "ask_user"]
"#,
    )?;
    let daemon = super::start(sandbox, bin)?;
    let session = seed_session(sandbox, bin)?;
    super::stop(daemon);
    Ok(session)
}

fn seed_session(sandbox: &Sandbox, bin: &std::path::Path) -> Result<String> {
    let seed = Cli::new(bin, sandbox)
        .args(["--headless", "-p", PARENT, "--json"])
        .success()?;
    let init = String::from_utf8(seed.stdout)?
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|event| event["type"] == "session_init")
        .ok_or("missing session_init from headless turn")?;
    let session = init["session_id"]
        .as_str()
        .ok_or("missing durable session ID")?;
    Ok(session.to_owned())
}

#[test]
fn daemon_wakes_a_dormant_parent_without_replaying_completed_work() -> Result<()> {
    let _serial = crate::support::serial();
    let mock = MockProvider::with_response(ANSWER)?;
    let sandbox = Sandbox::new()?;
    let bin = crate::support::binary_path()?;
    let session = seed_parent(&sandbox, &mock, &bin)?;
    let session = session.as_str();

    plans(&sandbox, session, false)?;
    let daemon = super::start(&sandbox, &bin)?;
    let daily = completed(&sandbox, session, "daily")?;
    super::stop(daemon);

    // Read receipts with the daemon offline. A paused or ungranted plan must
    // not spend an attempt or share a prompt with the active plan.
    let listing = inspect(&sandbox, &["list"])?;
    let rows = listing.as_array().ok_or("schedule list was not an array")?;
    for (id, state) in [("probe", "paused"), ("denied", "blocked")] {
        let row = rows
            .iter()
            .find(|row| row["id"] == id)
            .ok_or("missing plan")?;
        assert_eq!(row["state"], state);
        assert_eq!(row["attempts"], 0);
    }
    assert!(!mock.requests().iter().any(|r| r.body.contains(PROBE)));

    // Enabling the probe gives a positive signal that a second scheduler
    // actually ran. No arbitrary sleep is needed to test for duplicate work.
    plans(&sandbox, session, true)?;
    let daemon = super::start(&sandbox, &bin)?;
    completed(&sandbox, session, "probe")?;
    super::stop(daemon);
    assert_eq!(inspect(&sandbox, &["show", "daily"])?, daily);

    let calls = streamed(&mock);
    assert_eq!(calls.len(), 3, "unexpected model calls: {calls:?}");
    assert!(calls[0]["messages"].to_string().contains(PARENT));
    for (body, expected, other) in [(&calls[1], DAILY, PROBE), (&calls[2], PROBE, DAILY)] {
        let messages = body["messages"].to_string();
        assert!(messages.contains(expected));
        assert!(messages.contains("SCHEDULE_SCOUT_INSTRUCTION"));
        for private in [PARENT, other, BLOCKED] {
            assert!(
                !messages.contains(private),
                "unexpected context: {messages}"
            );
        }
        for tool in body["tools"].as_array().into_iter().flatten() {
            assert_eq!(
                tool["function"]["name"], "read_url",
                "unexpected capability: {tool}"
            );
        }
    }
    Ok(())
}

#[test]
fn crashed_inference_is_recorded_as_interrupted_without_being_dispatched_twice() -> Result<()> {
    let _serial = crate::support::serial();
    let mock = MockProvider::with_response(ANSWER)?;
    let sandbox = Sandbox::new()?;
    let bin = crate::support::binary_path()?;
    let session = seed_parent(&sandbox, &mock, &bin)?;
    plans(&sandbox, &session, false)?;

    let request = mock.hold_request(DAILY);
    let daemon = super::start(&sandbox, &bin)?;
    let socket = request.recv_timeout(Duration::from_secs(20))?;
    let claim = inspect(&sandbox, &["show", "daily"])?;
    assert_eq!(claim["state"], "running", "{claim}");
    assert_eq!(claim["attempts"], 1);
    // ChildGuard kills and reaps only the sandbox child. Keep its inference
    // socket open until the process is gone, ruling out a terminal response.
    drop(daemon);
    drop(socket);

    plans(&sandbox, &session, true)?;
    let daemon = super::start(&sandbox, &bin)?;
    completed(&sandbox, &session, "probe")?;
    super::stop(daemon);
    let daily = inspect(&sandbox, &["show", "daily"])?;
    assert_eq!(daily["state"], "finished", "{daily}");
    assert_eq!(daily["attempts"], 1);
    assert_eq!(daily["history"].as_array().unwrap().len(), 1);
    assert_eq!(daily["history"][0]["attempt"], claim["active"]);
    assert_eq!(daily["history"][0]["outcome"], "interrupted");
    assert_eq!(
        mock.requests()
            .iter()
            .filter(|call| call.body.contains(DAILY))
            .count(),
        1
    );
    Ok(())
}

#[test]
fn live_server_config_revokes_a_running_scout_and_enables_the_next_plan() -> Result<()> {
    let _serial = crate::support::serial();
    let mock = MockProvider::with_response(ANSWER)?;
    let sandbox = Sandbox::new()?;
    let bin = crate::support::binary_path()?;
    let session = seed_parent(&sandbox, &mock, &bin)?;
    plans(&sandbox, &session, false)?;
    let pending = mock.hold_request(DAILY);
    let daemon = super::start(&sandbox, &bin)?;
    let socket = pending.recv_timeout(Duration::from_secs(20))?;
    let path = sandbox.config_dir().join("server.toml");
    let source = std::fs::read_to_string(&path)?;
    sandbox.write_file(&path, source.replace("spawn = [\"scout\"]", "spawn = []"))?;
    let row = wait_for(&sandbox, "daily", |row| row["last_outcome"] == "cancelled")?;
    assert_eq!(row["state"], "blocked");
    drop(socket);
    plans(&sandbox, &session, true)?;
    completed(&sandbox, &session, "probe")?;
    super::stop(daemon);
    assert_eq!(inspect(&sandbox, &["show", "daily"])?["attempts"], 1);
    Ok(())
}

#[test]
fn event_changes_propagate_once_with_scoped_memory_and_acknowledgements() -> Result<()> {
    let _serial = crate::support::serial();
    let mock = MockProvider::with_response(
        r#"{"findings":[
            {"key":"hot","summary":"HIGH_EVIDENCE","url":"https://example.org/release","priority":"high"},
            {"key":"news","summary":"OTHER_EVIDENCE","url":"https://example.org/news","priority":"normal"}
        ]}"#,
    )?;
    let sandbox = Sandbox::new()?;
    let bin = crate::support::binary_path()?;
    let session = seed_parent(&sandbox, &mock, &bin)?;
    sandbox.write_file(
        &sandbox.config_dir().join("server.toml"),
        format!(
            r#"
[collaboration]
spawn = ["scout"]

[[schedules]]
id = "upstream"
session = "{session}"
role = "scout"
prompt = "SOURCE_TASK"
on_event = "release"
cooldown_secs = 1
tracking = {{ notify = "high" }}

[[schedules]]
id = "downstream"
session = "{session}"
role = "scout"
prompt = "REVIEW_TASK"
on_change = "upstream"
cooldown_secs = 1

[[schedules]]
id = "probe"
session = "{session}"
role = "scout"
prompt = "{PROBE}"
on_event = "checkpoint"
cooldown_secs = 1
"#
        ),
    )?;

    // Offline bursts coalesce. Replaying an older ID cannot displace the latest one.
    let undeclared = Cli::new(&super::server_binary(), &sandbox)
        .args(["schedule", "emit", "other", "PRIVATE_EVENT_0"])
        .output()?;
    assert!(!undeclared.status.success());
    let emit = |topic: &str, id: &str| inspect(&sandbox, &["emit", topic, id]);
    let a = emit("release", "PRIVATE_EVENT_A")?;
    let b = emit("release", "PRIVATE_EVENT_B")?;
    assert_eq!(a["accepted"], true);
    assert_eq!(b["accepted"], true);
    assert_ne!(a["token"], b["token"]);
    let replay = emit("release", "PRIVATE_EVENT_A")?;
    assert_eq!(replay["accepted"], false);
    assert_eq!(replay["token"], b["token"]);

    let daemon = super::start(&sandbox, &bin)?;
    let upstream = wait_success(&sandbox, "upstream", "watching", 1)?;
    let review = wait_success(&sandbox, "downstream", "watching", 1)?;
    super::stop(daemon);
    assert_eq!(upstream["remembered"], 2);
    assert_eq!(upstream["history"][0]["changed"], 2);

    let inbox = inspect(&sandbox, &["inbox"])?;
    assert_eq!(inbox.as_array().unwrap().len(), 1);
    let alert = &inbox[0];
    assert_eq!(alert["id"], "upstream");
    assert_eq!(alert["session"], session);
    assert_eq!(alert["attempt"], 1);
    assert_eq!(alert["findings"].as_array().unwrap().len(), 1);
    assert_eq!(alert["findings"][0]["summary"], "HIGH_EVIDENCE");
    let future = Cli::new(&super::server_binary(), &sandbox)
        .args(["schedule", "ack", "upstream", "2"])
        .output()?;
    assert!(!future.status.success());
    assert_eq!(inspect(&sandbox, &["inbox"])?, inbox);
    let ack = inspect(&sandbox, &["ack", "upstream", "1"])?;
    assert_eq!(ack["acknowledged_through"], 1);
    assert_eq!(inspect(&sandbox, &["inbox"])?, json!([]));

    // A separate signal proves that the daemon resumed polling before we
    // publish new work. The unchanged observations must cause no second review.
    let daemon = super::start(&sandbox, &bin)?;
    emit("checkpoint", "PRIVATE_EVENT_READY")?;
    wait_success(&sandbox, "probe", "watching", 1)?;
    assert_eq!(inspect(&sandbox, &["show", "upstream"])?, upstream);
    emit("release", "PRIVATE_EVENT_C")?;
    let latest = wait_success(&sandbox, "upstream", "watching", 2)?;
    assert_eq!(latest["remembered"], 2);
    assert_eq!(latest["history"][0]["changed"], 0);
    emit("checkpoint", "PRIVATE_EVENT_DONE")?;
    wait_success(&sandbox, "probe", "watching", 2)?;
    super::stop(daemon);
    assert_eq!(inspect(&sandbox, &["show", "downstream"])?, review);
    assert_eq!(inspect(&sandbox, &["inbox"])?, json!([]));

    let messages: Vec<_> = streamed(&mock)
        .into_iter()
        .map(|body| body["messages"].to_string())
        .collect();
    assert_eq!(messages.len(), 6);
    for (request, task, evidence) in [
        (&messages[1], "SOURCE_TASK", false),
        (&messages[2], "REVIEW_TASK", true),
        (&messages[3], PROBE, false),
        (&messages[4], "SOURCE_TASK", true),
        (&messages[5], PROBE, false),
    ] {
        for private in [
            PARENT,
            "PRIVATE_EVENT_",
            "SOURCE_TASK",
            "REVIEW_TASK",
            PROBE,
        ] {
            assert_eq!(request.contains(private), private == task, "{request}");
        }
        for finding in ["HIGH_EVIDENCE", "OTHER_EVIDENCE"] {
            assert_eq!(request.contains(finding), evidence, "{request}");
            if evidence {
                check_evidence(request, finding);
            }
        }
    }
    Ok(())
}

fn goal_plans(sandbox: &Sandbox, session: &str, enable_probe: bool) -> Result<()> {
    sandbox.write_file(
        &sandbox.config_dir().join("server.toml"),
        format!(
            r#"
[collaboration]
spawn = ["explore", "skill"]

[[schedules]]
id = "research"
session = "{session}"
role = "explore"
prompt = "RESEARCH_RUST_STABLE"
every_secs = 60
max_runs = 5
tracking = {{ notify = "all" }}
goal = {{ domains = ["compiler", "tools"], delegates = ["skill"], min_interval_secs = 1, max_interval_secs = 120 }}

[[schedules]]
id = "probe"
session = "{session}"
role = "explore"
prompt = "{PROBE}"
enabled = {enable_probe}
every_secs = 60
max_runs = 1
tracking = {{ notify = "all" }}
goal = {{ domains = ["compiler"], delegates = [], min_interval_secs = 1, max_interval_secs = 120 }}
"#
        ),
    )
}

#[test]
fn goal_investigates_delegates_reviews_and_stops_before_exhausting_budget() -> Result<()> {
    use nuo_protocol::SubAgentProfile;

    let _serial = crate::support::serial();
    let mock = MockProvider::with_response(ANSWER)?;
    let sandbox = Sandbox::new()?;
    let bin = crate::support::binary_path()?;
    let session = seed_parent(&sandbox, &mock, &bin)?;
    goal_plans(&sandbox, &session, false)?;

    let finding = |summary: &str| {
        json!({
            "key":"rust-stable", "summary":summary,
            "url":"https://example.org/rust", "priority":"normal"
        })
    };
    let investigate =
        json!({"action":"investigate","domain":"tools","key":"rust-stable","after_secs":1});
    let delegate = json!({"action":"delegate","role":"skill","domain":"tools","key":"rust-stable","after_secs":1});
    let unrelated = json!({"key":"compiler-beta", "summary":"UNRELATED_BETA",
        "url":"https://example.org/beta", "priority":"low"});
    mock.queue_json_replies([
        json!({"findings":[finding("INITIAL_DISCOVERY"), unrelated],"report":"CONTROLLER_NOTE_A","decision":investigate}),
        json!({"findings":[finding("REQUIRES_EXPERT_CHECK")],"report":"CONTROLLER_NOTE_B","decision":delegate}),
        json!({"findings":[finding("SPECIALIST_VERDICT")]}),
        json!({"findings":[],"report":"FINAL_RESEARCH_REPORT","decision":{"action":"stop"}}),
    ]);

    let daemon = super::start(&sandbox, &bin)?;
    let row = wait_success(&sandbox, "research", "finished", 4)?;
    super::stop(daemon);
    let history = row["history"].as_array().unwrap();
    assert_eq!(history.len(), 4);
    assert!(history.iter().all(|h| h["outcome"] == "succeeded"));
    // Use the persisted due time, independent of wall-clock test latency.
    for pair in history.windows(2) {
        let due: jiff::Timestamp = serde_json::from_value(pair[0]["attempt"]["due"].clone())?;
        let previous: jiff::Timestamp = serde_json::from_value(pair[1]["finished"].clone())?;
        assert_eq!(
            due.as_nanosecond() - previous.as_nanosecond(),
            1_000_000_000
        );
    }
    assert_eq!(history[2]["attempt"]["focus"], investigate);
    assert_eq!(history[1]["attempt"]["focus"], delegate);
    assert_eq!(
        history[1]["review"]["original"],
        finding("REQUIRES_EXPERT_CHECK")
    );
    assert_eq!(
        history[1]["review"]["result"],
        finding("SPECIALIST_VERDICT")
    );
    assert_eq!(row["remembered"], 2);
    assert_eq!(
        row["latest_change"]["findings"],
        json!([finding("SPECIALIST_VERDICT")])
    );
    assert_eq!(row["goal"]["completion"]["reason"], "stopped");
    assert_eq!(row["goal"]["completion"]["report"], "FINAL_RESEARCH_REPORT");
    assert!(row["next_due"].is_null());

    // A synthesis without new findings still produces an actionable owner alert.
    let inbox = inspect(&sandbox, &["inbox"])?;
    let completion = inbox
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["attempt"] == 4)
        .ok_or("missing final report")?;
    assert_eq!(completion["completion"], row["goal"]["completion"]);
    assert_eq!(completion["findings"], json!([]));
    inspect(&sandbox, &["ack", "research", "4"])?;
    assert_eq!(inspect(&sandbox, &["inbox"])?, json!([]));

    // Prove the scheduler restarted. Even a valid request for more work
    // cannot exceed the second goal's single authorized attempt.
    goal_plans(&sandbox, &session, true)?;
    mock.queue_json_replies([json!({
        "findings":[], "report":"PROBE_PROGRESS",
        "decision":{"action":"monitor","domain":"compiler","after_secs":60}
    })]);
    let daemon = super::start(&sandbox, &bin)?;
    let probe = wait_success(&sandbox, "probe", "finished", 1)?;
    super::stop(daemon);
    assert_eq!(inspect(&sandbox, &["show", "research"])?, row);
    let completion = &probe["goal"]["completion"];
    assert_eq!(completion["reason"], "budget_exhausted");
    assert_eq!(completion["report"], "PROBE_PROGRESS");
    let inbox = inspect(&sandbox, &["inbox"])?;
    assert_eq!(inbox.as_array().unwrap().len(), 1);
    assert_eq!(inbox[0]["id"], "probe");
    assert_eq!(inbox[0]["completion"], *completion);

    let calls = streamed(&mock);
    assert_eq!(calls.len(), 6);
    let probe_prompt = calls[5]["messages"].to_string();
    assert!(probe_prompt.contains(PROBE));
    assert!(!probe_prompt.contains("SPECIALIST_VERDICT"));
    for (index, role, evidence) in [
        (1, SubAgentProfile::EXPLORE, None),
        (2, SubAgentProfile::EXPLORE, Some("INITIAL_DISCOVERY")),
        (3, SubAgentProfile::SKILL, Some("REQUIRES_EXPERT_CHECK")),
        (4, SubAgentProfile::EXPLORE, Some("SPECIALIST_VERDICT")),
    ] {
        let messages = calls[index]["messages"].to_string();
        assert!(messages.contains(role.system_prompt), "{messages}");
        assert!(messages.contains("RESEARCH_RUST_STABLE"));
        assert!(!messages.contains(PARENT));
        assert!(!messages.contains(PROBE));
        assert!(!messages.contains("CONTROLLER_NOTE_"));
        if index == 4 {
            check_evidence(&messages, "REQUIRES_EXPERT_CHECK");
        }
        if matches!(index, 2 | 3) {
            assert!(!messages.contains("UNRELATED_BETA"));
        }
        if let Some(summary) = evidence {
            check_evidence(&messages, summary);
        }
    }
    Ok(())
}

fn team_plans(sandbox: &Sandbox, session: &str, enable_probe: bool) -> Result<()> {
    let team = r#"{ scouts = [{domain = "compiler", role = "explore"}, {domain = "tools", role = "explore"}] }"#;
    sandbox.write_file(
        &sandbox.config_dir().join("server.toml"),
        format!(
            r#"
[collaboration]
spawn = ["explore", "skill"]

[[schedules]]
id = "team"
session = "{session}"
role = "skill"
prompt = "TEAM_RESEARCH_TASK"
max_runs = 5
tracking = {{ notify = "high" }}
team = {team}

[[schedules]]
id = "probe"
session = "{session}"
role = "skill"
prompt = "{PROBE}"
enabled = {enable_probe}
max_runs = 3
tracking = {{ notify = "off" }}
team = {team}
"#
        ),
    )
}

fn check_team_requests(calls: &[Value]) {
    use nuo_protocol::SubAgentProfile;

    let messages: Vec<_> = calls
        .iter()
        .map(|call| call["messages"].to_string())
        .collect();
    assert_eq!(messages.len(), 5);
    for (index, request) in messages.iter().enumerate() {
        let role = if matches!(index, 2 | 4) {
            SubAgentProfile::SKILL
        } else {
            SubAgentProfile::EXPLORE
        };
        assert!(request.contains(role.system_prompt));
        assert!(request.contains("TEAM_RESEARCH_TASK"));
        assert!(!request.contains(PARENT));
        assert!(!request.contains(PROBE));
    }
    let surveys = &messages[..2];
    for domain in ["compiler", "tools"] {
        let assignment = format!(r#"first survey of domain \"{domain}\""#);
        assert_eq!(
            surveys.iter().filter(|m| m.contains(&assignment)).count(),
            1
        );
    }
    for survey in surveys {
        assert!(!survey.contains("CLAIM_"));
        assert!(!survey.contains("SHARED_EVIDENCE"));
    }
    let review = &messages[2];
    check_evidence(review, "CLAIM_ONE");
    check_evidence(review, "CLAIM_TWO");
    assert!(!review.contains("SHARED_EVIDENCE"));

    let follow_up = &messages[3];
    assert!(follow_up.contains(r#"scout for domain \"tools\""#));
    check_evidence(follow_up, "SHARED_EVIDENCE");
    assert!(!follow_up.contains("CLAIM_"));
    assert!(!follow_up.contains("REVIEW_VERDICT"));

    let synthesis = &messages[4];
    check_evidence(synthesis, "REVIEW_VERDICT");
    check_evidence(synthesis, "SHARED_EVIDENCE");
}

#[test]
fn team_surveys_in_parallel_then_resolves_conflicts_before_following_a_shared_lead() -> Result<()> {
    let _serial = crate::support::serial();
    let mock = MockProvider::with_response(ANSWER)?;
    let sandbox = Sandbox::new()?;
    let bin = crate::support::binary_path()?;
    let session = seed_parent(&sandbox, &mock, &bin)?;
    team_plans(&sandbox, &session, false)?;

    let finding = |key: &str, summary: &str| {
        json!({
            "key":key, "summary":summary, "priority":"normal",
            "url":format!("https://example.org/{key}")
        })
    };
    let shared = finding("shared", "SHARED_EVIDENCE");
    let survey = |claim: &str| {
        json!({
            "findings":[shared, finding("disputed", claim)],
            "leads":[{"key":"shared","domain":"tools"}]
        })
    };
    mock.queue_json_replies([
        survey("CLAIM_ONE"),
        survey("CLAIM_TWO"),
        json!({"findings":[finding("disputed","REVIEW_VERDICT")]}),
        json!({"findings":[shared]}),
        json!({"report":"TEAM_FINAL"}),
    ]);

    // Keep the first response outstanding until the second request arrives.
    // This proves overlap without a latency assumption or a fixed domain order.
    let first = mock.hold_request("TEAM_RESEARCH_TASK");
    let daemon = super::start(&sandbox, &bin)?;
    let reply = first.recv_timeout(Duration::from_secs(15))?;
    crate::support::eventually(Duration::from_secs(10), || {
        (streamed(&mock).len() >= 3).then_some(())
    })?;
    reply.send()?;
    let row = wait_success(&sandbox, "team", "finished", 5)?;
    super::stop(daemon);
    let team = &row["team"];
    assert_eq!(team["remaining"], 0);
    assert_eq!(team["completion"]["report"], "TEAM_FINAL");
    let dispute = &team["board"]["disputed"];
    assert_eq!(dispute["status"], "resolved");
    assert_eq!(dispute["claims"].as_array().unwrap().len(), 2);
    assert_eq!(dispute["conclusion"], finding("disputed", "REVIEW_VERDICT"));
    assert_eq!(team["board"]["shared"]["status"], "corroborated");
    assert_eq!(team["board"]["shared"]["nominations"]["tools"], 2);
    assert_eq!(team["deferred"], json!([]));
    let calls = streamed(&mock);
    check_team_requests(&calls[1..]);

    let inbox = inspect(&sandbox, &["inbox"])?;
    assert_eq!(inbox.as_array().unwrap().len(), 1);
    assert_eq!(inbox[0]["id"], "team");
    assert_eq!(inbox[0]["attempt"], 5);
    assert_eq!(inbox[0]["findings"], json!([]));
    assert_eq!(inbox[0]["completion"]["report"], "TEAM_FINAL");
    inspect(&sandbox, &["ack", "team", "5"])?;
    assert_eq!(inspect(&sandbox, &["inbox"])?, json!([]));

    // After a restart the second team can spend only its two surveys and
    // the reserved report. A duplicate proposal consumes no additional calls.
    team_plans(&sandbox, &session, true)?;
    let lead = json!({
        "findings":[finding("deferred","PROBE_EVIDENCE")],
        "leads":[{"key":"deferred","domain":"tools"}]
    });
    mock.queue_json_replies([lead.clone(), lead, json!({"report":"PROBE_FINAL"})]);
    let daemon = super::start(&sandbox, &bin)?;
    let probe = wait_success(&sandbox, "probe", "finished", 3)?;
    super::stop(daemon);
    assert_eq!(probe["team"]["deferred"], json!(["deferred"]));
    assert_eq!(probe["team"]["completion"]["report"], "PROBE_FINAL");
    assert_eq!(inspect(&sandbox, &["show", "team"])?, row);
    assert_eq!(inspect(&sandbox, &["inbox"])?, json!([]));
    let after = streamed(&mock);
    assert_eq!(after.len(), calls.len() + 3);
    for call in &after[calls.len()..] {
        let messages = call["messages"].to_string();
        assert!(messages.contains(PROBE));
        assert!(!messages.contains("TEAM_RESEARCH_TASK"));
        assert!(!messages.contains("REVIEW_VERDICT"));
        assert!(!messages.contains("SHARED_EVIDENCE"));
    }
    Ok(())
}

#[test]
fn team_recovers_a_partial_survey_wave_without_repeating_either_request() -> Result<()> {
    let _serial = crate::support::serial();
    let mock = MockProvider::with_response(ANSWER)?;
    let sandbox = Sandbox::new()?;
    let bin = crate::support::binary_path()?;
    let session = seed_parent(&sandbox, &mock, &bin)?;
    team_plans(&sandbox, &session, false)?;

    let survey = |summary: &str| {
        json!({
            "findings":[{"key":"release","summary":summary,
                "url":"https://example.org/release","priority":"normal"}],
            "leads":[]
        })
    };
    mock.queue_json_replies([
        survey("NEVER_DELIVERED"),
        survey("COMMITTED_EVIDENCE"),
        json!({"report":"RECOVERED_REPORT"}),
    ]);
    let pending = mock.hold_request("TEAM_RESEARCH_TASK");
    let daemon = super::start(&sandbox, &bin)?;
    let held = pending.recv_timeout(Duration::from_secs(15))?;
    let snapshot = wait_for(&sandbox, "team", |row| {
        row["history"].as_array().is_some_and(|h| !h.is_empty())
    })?;
    assert_eq!(snapshot["state"], "running");
    assert_eq!(snapshot["attempts"], 2);
    assert_eq!(snapshot["active"].as_array().unwrap().len(), 1);
    assert_eq!(snapshot["history"][0]["outcome"], "succeeded");
    // Kill only this daemon, after the other survey has durably settled.
    drop(daemon);
    drop(held);

    let daemon = super::start(&sandbox, &bin)?;
    let row = wait_for(&sandbox, "team", |row| row["state"] == "finished")?;
    super::stop(daemon);
    assert_eq!(row["attempts"], 3);
    let history = row["history"].as_array().unwrap();
    assert_eq!(history.len(), 3);
    assert!(history.contains(&snapshot["history"][0]));
    assert!(
        history
            .iter()
            .any(|h| h["attempt"] == snapshot["active"][0] && h["outcome"] == "interrupted")
    );
    assert_eq!(row["team"]["completion"]["report"], "RECOVERED_REPORT");
    let calls = streamed(&mock);
    assert_eq!(calls.len(), 4);
    let synthesis = calls[3]["messages"].to_string();
    check_evidence(&synthesis, "COMMITTED_EVIDENCE");
    assert!(!synthesis.contains("NEVER_DELIVERED"));
    Ok(())
}

fn patrol_plan(
    sandbox: &Sandbox,
    session: &str,
    anchor: jiff::Timestamp,
    cycle_budget: Option<u64>,
) -> Result<()> {
    let budget = cycle_budget.map_or_else(String::new, |n| format!("cycle_budget_nano_usd = {n}"));
    write_patrol(
        sandbox,
        session,
        &format!("at = \"{anchor}\"\nevery_secs = 60"),
        &format!("recheck_after_secs = 1\n{budget}"),
    )
}

fn write_patrol(sandbox: &Sandbox, session: &str, clock: &str, settings: &str) -> Result<()> {
    sandbox.write_file(
        &sandbox.config_dir().join("server.toml"),
        format!(
            r#"
[collaboration]
spawn = ["explore", "skill"]

[[schedules]]
id = "patrol"
session = "{session}"
role = "skill"
prompt = "PATROL_RESEARCH"
{clock}
max_runs = 7
tracking = {{ notify = "all" }}

[schedules.team]
scouts = [{{domain = "compiler", role = "explore"}}, {{domain = "tools", role = "explore"}}]

[schedules.team.patrol]
runs_per_cycle = 4
{settings}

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

#[test]
fn patrol_keeps_its_clock_and_rechecks_stale_evidence_across_daemon_restarts() -> Result<()> {
    let _serial = crate::support::serial();
    let mock = MockProvider::with_response(ANSWER)?;
    let sandbox = Sandbox::new()?;
    let bin = crate::support::binary_path()?;
    let session = seed_parent(&sandbox, &mock, &bin)?;
    let observation = |summary: &str| {
        json!({
            "key":"release","summary":summary,"url":"https://example.org/releases","priority":"normal"
        })
    };
    let original = observation("ORIGINAL_OBSERVATION");
    let updated = observation("UPDATED_OBSERVATION");
    let survey = json!({"findings":[original],"leads":[]});
    mock.queue_json_replies([
        survey.clone(),
        survey,
        json!({"report":"FIRST_PATROL_REPORT"}),
    ]);

    // The first scheduled slot is already due. Its successor is still in
    // the future, allowing a real restart without waiting a full minute.
    let anchor = jiff::Timestamp::new(jiff::Timestamp::now().as_second() - 50, 0)?;
    let next_slot = jiff::Timestamp::new(anchor.as_second() + 60, 0)?;
    patrol_plan(&sandbox, &session, anchor, None)?;
    let daemon = super::start(&sandbox, &bin)?;
    let first = wait_success(&sandbox, "patrol", "waiting", 3)?;
    super::stop(daemon);
    assert_eq!(first["next_due"], json!(next_slot));
    assert_eq!(first["team"]["cycles_completed"], 1);
    assert_eq!(first["team"]["remaining"], 4);
    assert_eq!(first["team"]["completion"]["report"], "FIRST_PATROL_REPORT");
    assert!(first["team"]["usage"]["requests"].as_u64().unwrap() >= 3);
    assert_eq!(streamed(&mock).len(), 4);

    // Neither new survey mentions the key. Rechecking is host-driven and
    // consumes one of the four remaining attempts before the reserved report.
    let empty = json!({"findings":[],"leads":[]});
    mock.queue_json_replies([
        empty.clone(),
        empty,
        json!({"findings":[updated]}),
        json!({"report":"SECOND_PATROL_REPORT"}),
    ]);
    let daemon = super::start(&sandbox, &bin)?;
    let row = wait_success(&sandbox, "patrol", "finished", 7)?;
    super::stop(daemon);
    let team = &row["team"];
    assert_eq!(team["remaining"], 0);
    assert_eq!(team["cycles_completed"], 2);
    assert_eq!(team["completion"]["report"], "SECOND_PATROL_REPORT");
    assert_eq!(team["knowledge"]["release"]["current"], updated);
    assert_eq!(team["knowledge"]["release"]["previous"], original);
    let cycles = team["cycles"].as_array().unwrap();
    assert_eq!(cycles.len(), 2);
    assert_eq!(cycles[1], first["team"]["cycles"][0]);
    assert_eq!(cycles[1]["last_attempt"], 3);
    assert_eq!(cycles[1]["report"], "FIRST_PATROL_REPORT");
    assert_eq!(cycles[0]["number"], 2);
    assert_eq!(cycles[0]["first_attempt"], 4);
    assert_eq!(cycles[0]["last_attempt"], 7);
    assert_eq!(cycles[0]["report"], "SECOND_PATROL_REPORT");
    let calls_in_cycle = cycles[0]["usage"]["requests"].as_u64().unwrap();
    assert!(calls_in_cycle >= 4);
    assert_eq!(
        team["usage"]["requests"],
        first["team"]["usage"]["requests"].as_u64().unwrap() + calls_in_cycle
    );
    let history = row["history"].as_array().unwrap();
    assert_eq!(history.len(), 4);
    for (index, entry) in history.iter().enumerate() {
        assert_eq!(entry["attempt"]["number"], 7 - index);
        let started: jiff::Timestamp = serde_json::from_value(entry["attempt"]["started"].clone())?;
        assert!(started >= next_slot);
    }

    let inbox = inspect(&sandbox, &["inbox"])?;
    assert_eq!(inbox.as_array().unwrap().len(), 2);
    for (alert, cycle) in inbox.as_array().unwrap().iter().zip(cycles) {
        assert_eq!(alert["id"], "patrol");
        assert_eq!(alert["attempt"], cycle["last_attempt"]);
        assert_eq!(alert["completion"]["report"], cycle["report"]);
    }
    inspect(&sandbox, &["ack", "patrol", "3"])?;
    assert_eq!(inspect(&sandbox, &["inbox"])?, json!([inbox[0]]));

    // One more live request proves the daemon is running after exhaustion.
    inspect(&sandbox, &["emit", "checkpoint", "resume"])?;
    let daemon = super::start(&sandbox, &bin)?;
    wait_success(&sandbox, "probe", "watching", 1)?;
    super::stop(daemon);
    // The projected "expired" flag can change merely with wall-clock time.
    let restarted = inspect(&sandbox, &["show", "patrol"])?;
    assert_eq!(restarted["state"], "finished");
    assert_eq!(restarted["history"], row["history"]);
    assert_eq!(restarted["team"]["cycles"], team["cycles"]);
    inspect(&sandbox, &["ack", "patrol", "7"])?;
    assert_eq!(inspect(&sandbox, &["inbox"])?, json!([]));
    check_patrol_requests(&streamed(&mock));
    Ok(())
}

fn check_patrol_requests(calls: &[Value]) {
    use nuo_protocol::SubAgentProfile;

    assert_eq!(calls.len(), 9);
    for (index, call) in calls.iter().enumerate().skip(1) {
        let messages = call["messages"].to_string();
        let profile = if matches!(index, 3 | 6 | 7) {
            SubAgentProfile::SKILL
        } else {
            SubAgentProfile::EXPLORE
        };
        assert!(messages.contains(profile.system_prompt));
        assert_eq!(messages.contains("PATROL_RESEARCH"), index <= 7);
        assert_eq!(messages.contains(PROBE), index == 8);
        assert!(!messages.contains(PARENT));
        assert!(!messages.contains("FIRST_PATROL_REPORT"));
        assert!(!messages.contains("SECOND_PATROL_REPORT"));
        assert_eq!(messages.contains("UPDATED_OBSERVATION"), index == 7);
        if (3..=6).contains(&index) {
            check_evidence(&messages, "ORIGINAL_OBSERVATION");
        } else if index == 8 {
            assert!(!messages.contains("ORIGINAL_OBSERVATION"));
        }
        if index == 7 {
            check_evidence(&messages, "UPDATED_OBSERVATION");
        }
    }
}

#[test]
fn patrol_with_a_monetary_limit_stops_before_calling_an_unpriced_model() -> Result<()> {
    let _serial = crate::support::serial();
    let mock = MockProvider::with_response(ANSWER)?;
    let sandbox = Sandbox::new()?;
    let bin = crate::support::binary_path()?;
    let session = seed_parent(&sandbox, &mock, &bin)?;
    let now = jiff::Timestamp::new(jiff::Timestamp::now().as_second(), 0)?;
    patrol_plan(&sandbox, &session, now, Some(10))?;
    let daemon = super::start(&sandbox, &bin)?;
    let row = wait_for(&sandbox, "patrol", |row| row["state"] == "finished")?;
    super::stop(daemon);
    assert_eq!(row["attempts"], 1);
    let team = &row["team"];
    assert_eq!(team["completion"]["reason"], "cost_unknown");
    assert_eq!(team["usage"]["requests"], 0);
    assert_eq!(team["usage"]["tokens"], 0);
    assert_eq!(team["usage"]["cost_nano_usd"], 0);
    assert_eq!(team["usage"]["incomplete"], true);
    assert_eq!(
        streamed(&mock).len(),
        1,
        "only the seed may reach the provider"
    );
    assert!(
        !mock
            .requests()
            .iter()
            .any(|request| request.body.contains("PATROL_RESEARCH"))
    );
    Ok(())
}

#[test]
fn priced_patrol_stops_on_real_provider_usage_and_excludes_the_parent() -> Result<()> {
    let _serial = crate::support::serial();
    let mock = MockProvider::with_response(ANSWER)?;
    let sandbox = Sandbox::new()?;
    let bin = crate::support::binary_path()?;
    // The loopback relay names its upstream. Only this sandbox declares
    // the synthetic USD rate of two nano per input and four per output.
    sandbox.write_file(
        &sandbox.config_dir().join("providers/lab/provider.toml"),
        format!(
            r#"
schema_version = 1
id = "lab"
name = "Lab"
root_url = "{}/v1"
default_protocol = "openai-chat-completions"
models = ["mock-1"]
[[pricing]]
models = ["mock-1"]
[pricing.card]
currency = "USD"
[[pricing.card.tiers]]
input_standard_nano_per_m = 2000000
output_standard_nano_per_m = 4000000
cache_read_nano_per_m = 0
cache_write_nano_per_m = 0
"#,
            mock.base_url()
        ),
    )?;
    let session = seed_with_model(&sandbox, &mock, &bin, "lab/mock-1")?;
    let now = jiff::Timestamp::new(jiff::Timestamp::now().as_second(), 0)?;
    patrol_plan(&sandbox, &session, now, Some(10))?;
    mock.queue_json_replies([json!({"findings":[],"leads":[]})]);
    let daemon = super::start(&sandbox, &bin)?;
    let row = wait_for(&sandbox, "patrol", |row| {
        row["team"]["completion"].is_object()
    })?;
    super::stop(daemon);
    assert_eq!(
        row["team"]["completion"]["reason"], "cycle_cost_limit",
        "{row}"
    );
    assert_eq!(row["state"], "waiting");
    assert_eq!(row["attempts"], 1);
    assert_eq!(
        row["team"]["usage"],
        json!({"requests":1,"tokens":6,"cost_nano_usd":14,"incomplete":false})
    );
    assert_eq!(streamed(&mock).len(), 2);
    Ok(())
}

fn planning_cycle(
    sandbox: &Sandbox,
    mock: &MockProvider,
    bin: &std::path::Path,
    proposals: &Value,
    governance: &str,
) -> Result<Value> {
    let session = seed_parent(sandbox, mock, bin)?;
    write_patrol(
        sandbox,
        &session,
        "every_secs = 120",
        &format!(
            r#"
recheck_after_secs = 3600

[schedules.team.patrol.planning]
min_interval_secs = 60
max_interval_secs = 240
{governance}
"#
        ),
    )?;
    let survey = json!({
        "findings":[{"key":"release","summary":"PLANNING_EVIDENCE",
            "url":"https://example.org/release","priority":"high"}],
        "leads":[]
    });
    mock.queue_json_replies([
        survey.clone(),
        survey,
        json!({"report":"PLANNING_REPORT", "proposals":proposals}),
    ]);

    let daemon = super::start(sandbox, bin)?;
    let row = wait_for(sandbox, "patrol", |row| {
        row["state"] == "waiting" && row["attempts"] == 3
    })?;
    super::stop(daemon);
    let team = &row["team"];
    assert_eq!(team["cycles_completed"], 1);
    assert_eq!(
        team["policy"]["scouts"],
        json!([
            {"domain":"compiler","role":"explore"},
            {"domain":"tools","role":"explore"}
        ])
    );
    // Adaptive intervals start at the persisted settlement, including
    // sub-second precision. They are independent of the original clock slot.
    let finished: jiff::Timestamp = serde_json::from_value(team["cycles"][0]["finished"].clone())?;
    let due: jiff::Timestamp = serde_json::from_value(row["next_due"].clone())?;
    let interval = team["planning"]["interval_secs"].as_u64().unwrap();
    assert_eq!(
        due.as_nanosecond() - finished.as_nanosecond(),
        i128::from(interval) * 1_000_000_000
    );

    let calls = streamed(mock);
    assert_eq!(calls.len(), 4);
    check_evidence(&calls[3]["messages"].to_string(), "PLANNING_EVIDENCE");
    Ok(row)
}

#[test]
fn planning_accelerates_on_evidence_without_applying_proposed_roster_changes() -> Result<()> {
    let _serial = crate::support::serial();
    let mock = MockProvider::with_response(ANSWER)?;
    let sandbox = Sandbox::new()?;
    let bin = crate::support::binary_path()?;
    let proposals = json!([
        {"action":"add","domain":"ecosystem","key":"release","rationale":"Check downstream impact"},
        {"action":"merge","domain":"compiler","into":"tools","key":"release","rationale":"Shared release cycle"},
        {"action":"focus","domain":"compiler","key":"release","rationale":"Confirm compatibility"}
    ]);
    let row = planning_cycle(&sandbox, &mock, &bin, &proposals, "")?;
    assert_eq!(row["last_outcome"], "succeeded", "{row}");
    assert_eq!(row["team"]["completion"]["report"], "PLANNING_REPORT");
    let planning = &row["team"]["planning"];
    assert_eq!(planning["reason"], "high_priority_change");
    assert_eq!(planning["interval_secs"], 60);
    assert_eq!(planning["proposals"], proposals);
    assert_eq!(planning["dismissed"], 0);
    assert_eq!(planning["focus"]["compiler"]["key"], "release");
    assert_eq!(planning["focus"]["compiler"]["reason"], "recommended");
    assert_eq!(planning["quality"]["compiler"]["surveys"], 1);
    assert_eq!(planning["quality"]["tools"]["surveys"], 1);
    assert!(planning["quality"]["ecosystem"].is_null());

    // A live probe witnesses restart while the patrol is still waiting.
    // Neither the proposed addition nor the merger is a dispatch grant.
    inspect(&sandbox, &["emit", "checkpoint", "resume"])?;
    let daemon = super::start(&sandbox, &bin)?;
    wait_success(&sandbox, "probe", "watching", 1)?;
    super::stop(daemon);
    let restarted = inspect(&sandbox, &["show", "patrol"])?;
    assert_eq!(restarted["attempts"], 3);
    assert_eq!(restarted["state"], "waiting");
    assert_eq!(restarted["next_due"], row["next_due"]);
    assert_eq!(restarted["team"]["planning"], *planning);
    assert_eq!(restarted["team"]["policy"], row["team"]["policy"]);
    let calls = streamed(&mock);
    assert_eq!(calls.len(), 5);
    let probe = calls[4]["messages"].to_string();
    assert!(probe.contains(PROBE));
    assert!(!probe.contains("PATROL_RESEARCH"));
    assert!(!probe.contains("PLANNING_EVIDENCE"));
    assert!(!probe.contains("PLANNING_REPORT"));
    Ok(())
}

#[test]
fn planning_rejects_unknown_focus_domains_without_accelerating_the_patrol() -> Result<()> {
    let _serial = crate::support::serial();
    let mock = MockProvider::with_response(ANSWER)?;
    let sandbox = Sandbox::new()?;
    let bin = crate::support::binary_path()?;
    let row = planning_cycle(
        &sandbox,
        &mock,
        &bin,
        &json!([
            {"action":"focus","domain":"unassigned","key":"release","rationale":"OUTSIDE_ROSTER"}
        ]),
        "",
    )?;
    let team = &row["team"];
    assert_eq!(row["last_outcome"], "failed", "{row}");
    assert_eq!(team["completion"]["reason"], "report_failed");
    assert!(team["completion"]["report"].is_null());
    let planning = &team["planning"];
    assert_eq!(planning["reason"], "degraded");
    assert_eq!(planning["interval_secs"], 240);
    assert_eq!(planning["proposals"], json!([]));
    assert_eq!(planning["focus"], json!({}));
    assert!(planning["quality"]["unassigned"].is_null());
    assert!(!row.to_string().contains("OUTSIDE_ROSTER"));
    Ok(())
}

fn check_review(review: &Value, id: &str, status: &str) {
    let proposals = review["proposals"].as_array().unwrap();
    assert_eq!(proposals.len(), 1);
    assert_eq!(proposals[0]["id"], id);
    assert_eq!(proposals[0]["status"], status, "{review}");

    // Decisions can change only the proposed next roster. The committed
    // survey belongs to the two original domains, even after approval.
    let active = review["active"].as_array().unwrap();
    let next = review["next_roster"].as_array().unwrap();
    let accepted = matches!(status, "approved" | "auto_approved");
    assert_eq!(active.len(), 2);
    assert_eq!(next.len(), 2 + usize::from(accepted));
    for domain in ["compiler", "tools"] {
        let member = json!({"domain":domain,"role":"explore"});
        assert!(
            active.contains(&member) && next.contains(&member),
            "{review}"
        );
    }
    assert_eq!(
        next.contains(&json!({"domain":"ecosystem","role":"explore"})),
        accepted
    );
}

fn governed_cycle(
    sandbox: &Sandbox,
    mock: &MockProvider,
    bin: &std::path::Path,
    automatic: bool,
) -> Result<String> {
    let auto_add = if automatic {
        r#"auto_add = ["ecosystem"]"#
    } else {
        ""
    };
    let governance = format!(
        r#"
[schedules.team.governance]
candidates = [{{domain = "ecosystem", role = "explore"}}]
{auto_add}
"#
    );
    let proposal = json!({
        "action":"add","domain":"ecosystem","key":"release","rationale":"Check downstream impact"
    });
    let row = planning_cycle(sandbox, mock, bin, &json!([proposal]), &governance)?;
    assert_eq!(row["last_outcome"], "succeeded", "{row}");
    let review = inspect(sandbox, &["review", "patrol"])?;
    let entry = &review["proposals"][0];
    assert_eq!(entry["proposal"], proposal);
    let id = entry["id"].as_str().ok_or("missing proposal id")?;
    assert_eq!(id.len(), 64);
    assert!(
        id.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    );
    check_review(
        &review,
        id,
        if automatic {
            "auto_approved"
        } else {
            "pending"
        },
    );
    Ok(id.to_owned())
}

fn approval_must_fail(sandbox: &Sandbox, id: &str) -> Result<()> {
    let outcome = Cli::new(&super::server_binary(), sandbox)
        .args(["schedule", "approve", "patrol", id])
        .timeout(Duration::from_secs(5))
        .output()?;
    assert!(!outcome.status.success(), "unexpected approval of {id}");
    Ok(())
}

#[test]
fn governance_approval_survives_restart_and_revocation_is_final() -> Result<()> {
    let _serial = crate::support::serial();
    let mock = MockProvider::with_response(ANSWER)?;
    let sandbox = Sandbox::new()?;
    let bin = crate::support::binary_path()?;
    let id = governed_cycle(&sandbox, &mock, &bin, false)?;

    // Keep the reference syntactically valid to exercise unknown-ID handling.
    let mut unknown = id.clone();
    unknown.replace_range(..1, if id.starts_with('0') { "1" } else { "0" });
    approval_must_fail(&sandbox, &unknown)?;
    check_review(&inspect(&sandbox, &["review", "patrol"])?, &id, "pending");

    let approved = inspect(&sandbox, &["approve", "patrol", &id])?;
    check_review(&approved, &id, "approved");
    assert_eq!(inspect(&sandbox, &["approve", "patrol", &id])?, approved);

    inspect(&sandbox, &["emit", "checkpoint", "resume"])?;
    let daemon = super::start(&sandbox, &bin)?;
    wait_success(&sandbox, "probe", "watching", 1)?;
    assert_eq!(inspect(&sandbox, &["review", "patrol"])?, approved);
    let revoked = inspect(&sandbox, &["revoke", "patrol", &id])?;
    check_review(&revoked, &id, "revoked");
    super::stop(daemon);

    approval_must_fail(&sandbox, &id)?;
    assert_eq!(inspect(&sandbox, &["review", "patrol"])?, revoked);
    assert_eq!(inspect(&sandbox, &["show", "patrol"])?["attempts"], 3);
    let calls = streamed(&mock);
    assert_eq!(calls.len(), 5);
    assert!(calls[4]["messages"].to_string().contains(PROBE));
    Ok(())
}

#[test]
fn governance_automatic_approval_is_revocable_and_manual_rejection_is_final() -> Result<()> {
    let _serial = crate::support::serial();
    let bin = crate::support::binary_path()?;
    for (automatic, operation, status) in
        [(true, "revoke", "revoked"), (false, "reject", "rejected")]
    {
        let mock = MockProvider::with_response(ANSWER)?;
        let sandbox = Sandbox::new()?;
        let id = governed_cycle(&sandbox, &mock, &bin, automatic)?;
        let decided = inspect(&sandbox, &[operation, "patrol", &id])?;
        check_review(&decided, &id, status);
        approval_must_fail(&sandbox, &id)?;
        assert_eq!(inspect(&sandbox, &["review", "patrol"])?, decided);
        assert_eq!(streamed(&mock).len(), 4);
    }
    Ok(())
}

#[test]
fn feedback_agenda_and_strategy_document_and_enforce_argument_counts() -> Result<()> {
    let sandbox = Sandbox::new()?;
    let host = super::server_binary();
    let command = || {
        Cli::new(&host, &sandbox)
            .arg("schedule")
            .timeout(Duration::from_secs(5))
    };
    let help = command().arg("--help").success()?;
    let text = String::from_utf8(help.stdout)?;
    assert!(text.contains("schedule feedback ID REF useful|irrelevant|disputed|clear"));
    assert!(text.contains("schedule agenda ID REF approve|reject|stop|clear"));
    assert!(text.contains("schedule strategy ID REF approve|reject|clear"));

    let reference = "a".repeat(64);
    for (op, label) in [
        ("feedback", "useful"),
        ("agenda", "approve"),
        ("strategy", "approve"),
    ] {
        for args in [
            &[op][..],
            &[op, "news", &reference],
            &[op, "news", &reference, label, "extra"],
        ] {
            let output = command().args(args.iter().copied()).output()?;
            assert!(!output.status.success(), "{args:?}");
            assert!(String::from_utf8(output.stderr)?.contains(&format!("{op} ID [REF")));
        }
    }
    Ok(())
}
