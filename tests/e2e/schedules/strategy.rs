//! Milestones direct existing scouts. Only a funded investigation spends
//! a probe, and its proposed question must cite the assigned domain's work.
use super::{ANSWER, PARENT, PROBE, check_evidence, inspect, seed_parent, streamed, wait_success};
use crate::{
    start, stop,
    support::{MockProvider, Result, Sandbox},
};
use nuo_protocol::SubAgentProfile;
use serde_json::{Value, json};
use std::path::Path;

const COMPILER: &str = "Determine which legacy archives the compiler still accepts.";
const TOOLS: &str = "Measure build tool support for the new cache format.";
const QUESTION: &str = "Can existing archives be reused with the new build cache?";

fn plan(sandbox: &Sandbox, session: &str, domains: &[&str], enabled: bool) -> Result<()> {
    let scouts = domains
        .iter()
        .map(|domain| format!(r#"{{domain = "{domain}", role = "explore"}}"#))
        .collect::<Vec<_>>()
        .join(", ");
    let runs = domains.len() + 3;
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
prompt = "Study release compatibility."
every_secs = 120
max_runs = {limit}
tracking = {{ notify = "all" }}

[schedules.team]
scouts = [{scouts}]
[schedules.team.patrol]
runs_per_cycle = {runs}
recheck_after_secs = 3600
[schedules.team.patrol.planning]
min_interval_secs = 60
max_interval_secs = 240
[schedules.team.exploration]
[schedules.team.agenda]
[schedules.team.strategy]
max_probes = 3
[[schedules.team.strategy.milestones]]
id = "compat"
domain = "compiler"
objective = "{COMPILER}"
weight = 2
[[schedules.team.strategy.milestones]]
id = "cache"
domain = "tools"
objective = "{TOOLS}"
weight = 1

[[schedules]]
id = "probe"
session = "{session}"
role = "explore"
prompt = "{PROBE}"
on_event = "checkpoint"
"#,
            limit = 2 * runs,
        ),
    )
}

fn first_cycle(
    sandbox: &Sandbox,
    mock: &MockProvider,
    bin: &Path,
    domains: &[&str],
    agenda: Value,
) -> Result<(String, Value, usize)> {
    let session = seed_parent(sandbox, mock, bin)?;
    plan(sandbox, &session, domains, false)?;
    let snapshot = inspect(sandbox, &["show", "research"])?;
    let preview = inspect(sandbox, &["agenda", "research"])?;
    assert_eq!(snapshot["state"], "paused");
    assert_eq!(snapshot["attempts"], 0);
    assert_eq!(preview["open"], false);
    assert_eq!(preview["items"], json!([]));
    assert_eq!(preview["strategy"], snapshot["team"]["strategy"]);
    assert_eq!(preview["strategy"]["action"], "seek_evidence");
    assert_eq!(preview["strategy"]["remaining"], 3);
    plan(sandbox, &session, domains, true)?;
    let keys = &["a", "b", "c", "d"][..domains.len()];
    let surveys = keys.iter().map(|key| {
        json!({"findings":[{"key":key,"summary":format!("OBSERVATION_{key}"),
            "url":format!("https://{key}.example/releases"),"priority":"normal"}],"leads":[]})
    });
    mock.queue_json_replies(surveys.chain([json!({"report":"STRATEGY_REPORT","agenda":agenda})]));
    let daemon = start(sandbox, bin)?;
    let row = wait_success(sandbox, "research", "waiting", domains.len() as u64 + 1)?;
    stop(daemon);
    assert_eq!(row["team"]["completion"]["report"], "STRATEGY_REPORT");
    assert_eq!(row["team"]["usage"]["requests"], domains.len() + 1);

    let calls = streamed(mock);
    assert_eq!(calls.len(), domains.len() + 2, "parent, surveys and report");
    let prompts: Vec<_> = calls[1..=domains.len()]
        .iter()
        .map(|call| call["messages"].to_string())
        .collect();
    let mut compiler = None;
    for domain in domains {
        let assignment = format!(r#"first survey of domain \"{domain}\""#);
        let index = prompts
            .iter()
            .position(|p| p.contains(&assignment))
            .ok_or("missing survey")?;
        let prompt = &prompts[index];
        assert!(prompt.contains(SubAgentProfile::EXPLORE.system_prompt));
        assert!(!prompt.contains(PARENT));
        assert_eq!(prompt.contains(COMPILER), *domain == "compiler");
        assert_eq!(prompt.contains(TOOLS), *domain == "tools");
        if *domain == "compiler" {
            compiler = Some(index);
        }
    }
    let report = calls.last().unwrap()["messages"].to_string();
    assert!(report.contains(SubAgentProfile::SKILL.system_prompt));
    assert!(report.contains("milestone") && report.contains(COMPILER) && report.contains(TOOLS));
    for key in keys {
        check_evidence(&report, &format!("OBSERVATION_{key}"));
    }
    Ok((session, row, compiler.ok_or("missing compiler survey")?))
}

fn check_strategy(strategy: &Value) {
    assert_eq!(strategy["max_probes"], 3);
    assert_eq!(strategy["spent"], 0);
    assert_eq!(strategy["remaining"], 3);
    let milestones = strategy["milestones"].as_array().unwrap();
    assert_eq!(milestones.len(), 2);
    for (id, domain, objective, weight, status) in [
        ("compat", "compiler", COMPILER, 2, "proposed"),
        ("cache", "tools", TOOLS, 1, "uncovered"),
    ] {
        let goal = milestones.iter().find(|m| m["id"] == id).unwrap();
        assert_eq!(goal["domain"], domain);
        assert_eq!(goal["objective"], objective);
        assert_eq!(goal["weight"], weight);
        assert_eq!(goal["status"], status);
        assert_eq!(goal["accept_proposals"], true);
        assert_eq!(goal["probes"], 0);
    }
}

#[test]
fn strategy_scopes_objectives_and_preserves_unspent_probes_while_approval_is_pending() -> Result<()>
{
    let _serial = crate::support::serial();
    let sandbox = Sandbox::new()?;
    let mock = MockProvider::with_response(ANSWER)?;
    let bin = crate::support::binary_path()?;
    let domains = ["compiler", "tools"];
    let agenda = json!([{"question":QUESTION,"keys":["a","b"],"milestone":"compat"}]);
    let (session, row, _) = first_cycle(&sandbox, &mock, &bin, &domains, agenda)?;
    let team = &row["team"];
    assert_eq!(team["remaining"], 7);
    check_strategy(&team["strategy"]);

    let preview = inspect(&sandbox, &["agenda", "research"])?;
    assert_eq!(preview["strategy"], team["strategy"]);
    assert_eq!(preview["items"].as_array().unwrap().len(), 1);
    let item = &preview["items"][0];
    assert_eq!(item["question"], QUESTION);
    assert_eq!(item["milestone"], "compat");
    assert_eq!(item["status"], "proposed");
    assert_eq!(item["will_start"], false);
    assert!(item["pending"].is_null());

    // A separate event proves the daemon is live after pausing the patrol.
    plan(&sandbox, &session, &domains, false)?;
    inspect(&sandbox, &["emit", "checkpoint", "restart"])?;
    let daemon = start(&sandbox, &bin)?;
    wait_success(&sandbox, "probe", "watching", 1)?;
    stop(daemon);
    assert_eq!(inspect(&sandbox, &["agenda", "research"])?, preview);
    let paused = inspect(&sandbox, &["show", "research"])?;
    assert_eq!(paused["state"], "paused");
    assert_eq!(paused["attempts"], 3);
    assert_eq!(paused["team"]["usage"], team["usage"]);
    assert_eq!(paused["team"]["strategy"], team["strategy"]);
    let calls = streamed(&mock);
    assert_eq!(calls.len(), 5);
    let checkpoint = calls[4]["messages"].to_string();
    assert!(checkpoint.contains(PROBE));
    for private in [COMPILER, TOOLS, QUESTION, "STRATEGY_REPORT"] {
        assert!(!checkpoint.contains(private));
    }
    Ok(())
}

#[test]
fn strategy_dismisses_a_question_with_no_evidence_from_the_milestone_domain() -> Result<()> {
    let _serial = crate::support::serial();
    let sandbox = Sandbox::new()?;
    let mock = MockProvider::with_response(ANSWER)?;
    let bin = crate::support::binary_path()?;
    // Survey arrival order is unconstrained. The mock assigns a,b,c,d in
    // arrival order, so exactly one disjoint pair includes compiler evidence.
    let agenda = json!([
        {"question":QUESTION,"keys":["a","b"],"milestone":"compat"},
        {"question":"Which archive reader versions are compatible?","keys":["c","d"],"milestone":"compat"}
    ]);
    let (_, row, compiler) = first_cycle(
        &sandbox,
        &mock,
        &bin,
        &["compiler", "tools", "editor", "runtime"],
        agenda.clone(),
    )?;
    let round = &row["team"]["cycles"][0]["agenda"];
    assert_eq!(round["dismissed"], 1);
    assert_eq!(round["merged"], 0);
    let preview = inspect(&sandbox, &["agenda", "research"])?;
    check_strategy(&preview["strategy"]);
    assert_eq!(preview["items"].as_array().unwrap().len(), 1);
    let accepted = &preview["items"][0];
    assert_eq!(accepted["milestone"], "compat");
    assert_eq!(accepted["question"], agenda[compiler / 2]["question"]);
    assert_eq!(accepted["keys"], agenda[compiler / 2]["keys"]);
    Ok(())
}
