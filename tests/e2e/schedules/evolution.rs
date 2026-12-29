//! A queued strategy decision can be inspected offline. Only a later claim
//! may commit the revision and change the patrol's research objectives.
use super::{ANSWER, PROBE, check_evidence, inspect, seed_parent, streamed, wait_success};
use crate::{
    server_binary, start, stop,
    support::{Cli, MockProvider, Result, Sandbox},
};
use serde_json::{Value, json};
use std::time::Duration;

const ORIGINAL: &str = "Check compiler compatibility.";
const PROPOSED: &str = "Check supply chain.";

fn plan(sandbox: &Sandbox, session: &str, enabled: bool) -> Result<()> {
    configure(sandbox, session, enabled, "")
}

fn configure(
    sandbox: &Sandbox,
    session: &str,
    enabled: bool,
    extra_milestones: &str,
) -> Result<()> {
    sandbox.write_file(
        &sandbox.config_dir().join("server.toml"),
        format!(
            r#"
[collaboration]
spawn = ["explore", "skill"]

[[schedules]]
id = "research"
session = "{session}"
enabled = {enabled}
role = "skill"
prompt = "Study release engineering."
every_secs = 120
max_runs = 15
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
[schedules.team.strategy]
max_probes = 3
[schedules.team.strategy.evolution]
[[schedules.team.strategy.milestones]]
id = "compat"
domain = "compiler"
objective = "{ORIGINAL}"
weight = 2
{extra_milestones}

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
        .args(["schedule", "strategy", "research", reference, action])
        .timeout(Duration::from_secs(5))
        .output()?;
    assert!(!result.status.success(), "accepted {reference} {action}");
    Ok(())
}

fn unchanged(view: &Value) {
    assert_eq!(view["id"], "research");
    assert_eq!(view["history"], json!([]));
    let strategy = &view["strategy"];
    assert_eq!(strategy["spent"], 0);
    assert_eq!(strategy["remaining"], 3);
    let evolution = &strategy["evolution"];
    assert_eq!(
        evolution["verdicts"],
        json!({"helpful":0,"mistake":0,"unrated":0,"mistake_rate":null})
    );
    assert_eq!(evolution["remaining"], evolution["max_changes"]);
    assert_eq!(evolution["used_ids"], json!(["compat"]));
    assert_eq!(evolution["history"], json!([]));
    let goals = strategy["milestones"].as_array().unwrap();
    assert_eq!(goals.len(), 1);
    assert_eq!(goals[0]["id"], "compat");
    assert_eq!(goals[0]["objective"], ORIGINAL);
}

#[test]
fn strategy_revision_survives_restart_without_changing_active_milestones() -> Result<()> {
    let _serial = crate::support::serial();
    let sandbox = Sandbox::new()?;
    let mock = MockProvider::with_response(ANSWER)?;
    let bin = crate::support::binary_path()?;
    let session = seed_parent(&sandbox, &mock, &bin)?;
    let preview = || inspect(&sandbox, &["strategy", "research"]);

    plan(&sandbox, &session, false)?;
    let initial = preview()?;
    unchanged(&initial);
    assert_eq!(initial["attempt"], 0);
    assert_eq!(initial["open"], false);
    assert_eq!(initial.get("revision"), Some(&Value::Null));
    must_fail(&sandbox, &"0".repeat(64), "approve")?;
    assert_eq!(preview()?, initial);

    plan(&sandbox, &session, true)?;
    let proposal = json!({
        "action":"add","from":[],
        "to":[{"id":"supply","domain":"compiler","objective":PROPOSED,"weight":1}],
        "keys":["a","b"],
        "rationale":"Check provenance now that compiler builds depend on a new registry."
    });
    mock.queue_json_replies([
        json!({"findings":[{"key":"a","summary":"COMPILER_DEPENDENCY","url":"https://compiler.example/releases","priority":"normal"}],"leads":[]}),
        json!({"findings":[{"key":"b","summary":"BUILD_REGISTRY","url":"https://tools.example/registry","priority":"normal"}],"leads":[]}),
        json!({"report":"REVISION_REPORT","revision":proposal}),
    ]);
    let daemon = start(&sandbox, &bin)?;
    let first = wait_success(&sandbox, "research", "waiting", 3)?;
    stop(daemon);
    assert_eq!(first["team"]["completion"]["report"], "REVISION_REPORT");
    let calls = streamed(&mock);
    assert_eq!(calls.len(), 4);
    let prompt = calls[3]["messages"].to_string();
    assert!(prompt.contains("revision") && prompt.contains(ORIGINAL));
    check_evidence(&prompt, "COMPILER_DEPENDENCY");
    check_evidence(&prompt, "BUILD_REGISTRY");

    let proposed = preview()?;
    unchanged(&proposed);
    assert_eq!(proposed["attempt"], 3);
    assert_eq!(proposed["open"], true);
    let revision = &proposed["revision"];
    assert_eq!(revision["status"], "proposed");
    assert_eq!(revision["proposal"], proposal);
    assert_eq!(revision["supersedes"], json!([]));
    assert_eq!(revision["will_apply"], false);
    assert_eq!(revision.get("pending"), Some(&Value::Null));
    let domains = revision["domains"].as_array().unwrap();
    assert_eq!(domains.len(), 2);
    for domain in ["compiler", "tools"] {
        assert!(domains.iter().any(|d| d == domain));
    }
    let reference = revision["reference"]
        .as_str()
        .ok_or("missing revision reference")?;
    assert_eq!(reference.len(), 64);
    assert!(
        reference
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    );
    let decide = |action: &str| inspect(&sandbox, &["strategy", "research", reference, action]);
    must_fail(&sandbox, reference, "helpful")?;
    assert_eq!(preview()?, proposed);
    let approved = decide("approve")?;
    unchanged(&approved);
    assert_eq!(approved["revision"]["pending"], "approve");
    assert_eq!(approved["revision"]["will_apply"], true);
    assert_eq!(decide("approve")?, approved);
    let mut unknown = reference.to_owned();
    unknown.replace_range(..1, if reference.starts_with('0') { "1" } else { "0" });
    must_fail(&sandbox, &unknown, "reject")?;
    must_fail(&sandbox, &reference[..12], "clear")?;
    must_fail(&sandbox, reference, "stop")?;
    assert_eq!(preview()?, approved);
    // A pending approval has a genuine reference, but only an applied
    // revision can be rated. Invalid writes must leave the ballot intact.
    for verdict in ["helpful", "mistake", "unrate"] {
        must_fail(&sandbox, reference, verdict)?;
        must_fail(&sandbox, &unknown, verdict)?;
        must_fail(&sandbox, &reference[..12], verdict)?;
        assert_eq!(preview()?, approved);
    }

    // Wake only the independent checkpoint while the research plan is paused.
    plan(&sandbox, &session, false)?;
    inspect(&sandbox, &["emit", "checkpoint", "resume"])?;
    let daemon = start(&sandbox, &bin)?;
    wait_success(&sandbox, "probe", "watching", 1)?;
    assert_eq!(preview()?, approved);
    assert_eq!(decide("clear")?, proposed);
    let rejected = decide("reject")?;
    unchanged(&rejected);
    assert_eq!(rejected["revision"]["pending"], "reject");
    assert_eq!(rejected["revision"]["will_apply"], false);
    stop(daemon);

    must_fail(&sandbox, reference, "mistake")?;
    assert_eq!(preview()?, rejected);
    let paused = inspect(&sandbox, &["show", "research"])?;
    assert_eq!(paused["state"], "paused");
    assert_eq!(paused["attempts"], 3);
    assert_eq!(paused["team"]["usage"], first["team"]["usage"]);
    assert_eq!(paused["team"]["strategy"], first["team"]["strategy"]);
    let calls = streamed(&mock);
    assert_eq!(calls.len(), 5);
    let checkpoint = calls[4]["messages"].to_string();
    assert!(checkpoint.contains(PROBE));
    for private in [ORIGINAL, PROPOSED, "REVISION_REPORT"] {
        assert!(!checkpoint.contains(private));
    }
    Ok(())
}

#[test]
fn strategy_report_without_a_revision_offers_no_reference_to_approve() -> Result<()> {
    let _serial = crate::support::serial();
    let sandbox = Sandbox::new()?;
    let mock = MockProvider::with_response(ANSWER)?;
    let bin = crate::support::binary_path()?;
    let session = seed_parent(&sandbox, &mock, &bin)?;
    plan(&sandbox, &session, true)?;
    let survey = json!({"findings":[],"leads":[]});
    mock.queue_json_replies([survey.clone(), survey, json!({"report":"No change."})]);
    let daemon = start(&sandbox, &bin)?;
    wait_success(&sandbox, "research", "waiting", 3)?;
    stop(daemon);

    let view = inspect(&sandbox, &["strategy", "research"])?;
    unchanged(&view);
    assert_eq!(view["attempt"], 3);
    assert_eq!(view.get("revision"), Some(&Value::Null));
    must_fail(&sandbox, &"0".repeat(64), "approve")?;
    assert_eq!(inspect(&sandbox, &["strategy", "research"])?, view);
    assert_eq!(streamed(&mock).len(), 4);
    Ok(())
}

fn question<'a>(view: &'a Value, milestone: &str) -> &'a Value {
    view["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|q| q["milestone"] == milestone)
        .unwrap()
}

#[test]
fn strategy_retirement_hides_affected_questions_until_cleared() -> Result<()> {
    let _serial = crate::support::serial();
    let sandbox = Sandbox::new()?;
    let mock = MockProvider::with_response(ANSWER)?;
    let bin = crate::support::binary_path()?;
    let session = seed_parent(&sandbox, &mock, &bin)?;
    configure(
        &sandbox,
        &session,
        true,
        r#"
[[schedules.team.strategy.milestones]]
id = "cache"
domain = "tools"
objective = "Check build cache reuse."
weight = 1
"#,
    )?;
    // Regardless of survey arrival order, both pairs have evidence from each domain.
    let survey = |a: &str, b: &str| {
        json!({"findings":[
        {"key":a,"summary":format!("Compiler format {a}"),"url":format!("https://{a}.example/release"),"priority":"normal"},
        {"key":b,"summary":format!("Cache format {b}"),"url":format!("https://{b}.example/release"),"priority":"normal"}
    ],"leads":[]})
    };
    mock.queue_json_replies([
        survey("a","b"),
        survey("c","d"),
        json!({"report":"Review the compiler objective.","agenda":[
            {"question":"Are both compiler formats supported?","keys":["a","c"],"milestone":"compat"},
            {"question":"Can both caches be reused?","keys":["b","d"],"milestone":"cache"}
        ],"revision":{"action":"retire","from":["compat"],"to":[],"keys":["a","c"],
            "rationale":"Both releases describe the compatibility boundary."}}),
    ]);
    let daemon = start(&sandbox, &bin)?;
    wait_success(&sandbox, "research", "waiting", 3)?;
    stop(daemon);

    let agenda = || inspect(&sandbox, &["agenda", "research"]);
    let first = agenda()?;
    let compat = question(&first, "compat");
    let cache = question(&first, "cache");
    let approve = |item: &Value| {
        inspect(
            &sandbox,
            &[
                "agenda",
                "research",
                item["reference"].as_str().unwrap(),
                "approve",
            ],
        )
    };
    assert_eq!(question(&approve(compat)?, "compat")["will_start"], true);
    let review = inspect(&sandbox, &["strategy", "research"])?;
    let change = &review["revision"];
    assert_eq!(change["supersedes"], json!([compat["id"]]));
    let reference = change["reference"]
        .as_str()
        .ok_or("missing retirement reference")?;
    let decide = |action: &str| inspect(&sandbox, &["strategy", "research", reference, action]);
    assert_eq!(decide("approve")?["revision"]["will_apply"], true);
    let projected = agenda()?;
    let retired = question(&projected, "compat");
    assert_eq!(retired["status"], "superseded");
    assert!(retired.get("reference").is_none());
    assert!(retired.get("will_start").is_none());
    assert_eq!(question(&projected, "cache")["status"], "proposed");
    assert!(approve(compat).is_err());

    // Writing an unrelated decision must not discard temporarily hidden votes.
    approve(cache)?;
    decide("clear")?;
    let restored = agenda()?;
    for id in ["compat", "cache"] {
        assert_eq!(question(&restored, id)["pending"], "approve");
    }
    assert_eq!(streamed(&mock).len(), 4);
    Ok(())
}

#[test]
#[ignore = "uses a real 60-second patrol interval"]
fn strategy_verdicts_follow_applied_references_across_a_real_rollover() -> Result<()> {
    let _serial = crate::support::serial();
    let sandbox = Sandbox::new()?;
    let mock = MockProvider::with_response(ANSWER)?;
    let bin = crate::support::binary_path()?;
    let session = seed_parent(&sandbox, &mock, &bin)?;
    plan(&sandbox, &session, true)?;
    let preview = || inspect(&sandbox, &["strategy", "research"]);
    let vote = |id: &str, op: &str| inspect(&sandbox, &["strategy", "research", id, op]);
    let finding = |key: &str| {
        json!({"findings":[{
            "key":key,"summary":format!("Confirmed update {key}"),
            "url":format!("https://{key}.example/releases"),"priority":"high"
        }],"leads":[]})
    };
    let addition = |keys: [&str; 2], id: &str, domain: &str, objective: &str| {
        json!({"report":format!("Study {id}"),"revision":{
            "action":"add","from":[],"keys":keys,
            "to":[{"id":id,"domain":domain,"objective":objective,"weight":1}],
            "rationale":format!("Release changes justify checking {id}.")
        }})
    };
    mock.queue_json_replies([
        finding("a"),
        finding("b"),
        addition(["a", "b"], "supply", "compiler", PROPOSED),
        finding("c"),
        finding("d"),
        addition(["c", "d"], "cache", "tools", "Check cache compatibility."),
    ]);
    let daemon = start(&sandbox, &bin)?;
    wait_success(&sandbox, "research", "waiting", 3)?;
    let first = preview()?;
    let applied = first["revision"]["reference"]
        .as_str()
        .ok_or("missing first proposal")?;
    assert_eq!(vote(applied, "approve")?["revision"]["will_apply"], true);
    must_fail(&sandbox, applied, "helpful")?;

    // The first high-priority batch selects the real 60-second patrol interval.
    let deadline = std::time::Instant::now() + Duration::from_secs(85);
    while streamed(&mock).len() < 7 && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(500));
    }
    let second = wait_success(&sandbox, "research", "waiting", 6)?;
    stop(daemon);
    assert_eq!(streamed(&mock).len(), 7);
    assert_eq!(second["team"]["completion"]["report"], "Study cache");
    let active = preview()?;
    assert_eq!(active["history"].as_array().unwrap().len(), 1);
    assert_eq!(active["history"][0]["reference"], applied);
    assert_eq!(active["history"][0].get("verdict"), Some(&Value::Null));
    let pending = active["revision"]["reference"]
        .as_str()
        .ok_or("missing next proposal")?;
    assert_ne!(pending, applied);
    let approved = vote(pending, "approve")?;
    assert_eq!(approved["revision"]["pending"], "approve");
    assert_eq!(
        approved["strategy"]["evolution"]["verdicts"],
        json!({"helpful":0,"mistake":0,"unrated":1,"mistake_rate":null})
    );

    // Each operation is a new CLI process. The daemon is offline throughout.
    for (op, verdict, counts) in [
        (
            "helpful",
            json!("helpful"),
            json!({"helpful":1,"mistake":0,"unrated":0,"mistake_rate":0.0}),
        ),
        (
            "mistake",
            json!("mistake"),
            json!({"helpful":0,"mistake":1,"unrated":0,"mistake_rate":1.0}),
        ),
        (
            "unrate",
            Value::Null,
            json!({"helpful":0,"mistake":0,"unrated":1,"mistake_rate":null}),
        ),
    ] {
        let rated = vote(applied, op)?;
        assert_eq!(rated["history"][0].get("verdict"), Some(&verdict));
        assert_eq!(rated["strategy"]["evolution"]["verdicts"], counts);
        assert_eq!(rated["revision"], approved["revision"]);
        assert_eq!(rated["attempt"], 6);
        assert_eq!(vote(applied, op)?, rated);
        must_fail(&sandbox, pending, op)?;
        must_fail(&sandbox, applied, "approve")?;
        assert_eq!(preview()?, rated);
        if op == "helpful" {
            let rejected = vote(pending, "reject")?;
            assert_eq!(rejected["revision"]["pending"], "reject");
            assert_eq!(rejected["history"][0]["verdict"], "helpful");
            assert_eq!(vote(pending, "approve")?, rated);

            let isolated = Sandbox::new()?;
            let other_mock = MockProvider::with_response(ANSWER)?;
            let other_session = seed_parent(&isolated, &other_mock, &bin)?;
            plan(&isolated, &other_session, false)?;
            must_fail(&isolated, applied, "mistake")?;
            unchanged(&inspect(&isolated, &["strategy", "research"])?);
            assert_eq!(preview()?, rated);
        }
    }
    assert_eq!(preview()?, approved);
    assert_eq!(streamed(&mock).len(), 7);
    Ok(())
}
