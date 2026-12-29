//! Only an independent check can promote a new direction to a finding.
use super::{ANSWER, PARENT, check_evidence, inspect, seed_parent, streamed, wait_success};
use crate::{
    start, stop,
    support::{MockProvider, Result, Sandbox},
};
use nuo_protocol::SubAgentProfile;
use serde_json::{Value, json};
use std::{path::Path, time::Duration};

const TASK: &str = "EXPLORE_RELEASE_CHANGES";
const ORIGINAL: &str = "RELEASE_EVIDENCE";
const NOVEL: &str = "NEW_FORMAT_EVIDENCE";
const SOURCE_URL: &str = "https://example.net/format";
const REPORT: &str = "DISCOVERY_REPORT";

fn team(session: &str, id: &str, task: &str, enabled: bool, sharing: &str) -> String {
    format!(
        r#"
[[schedules]]
id = "{id}"
session = "{session}"
role = "skill"
prompt = "{task}"
enabled = {enabled}
every_secs = 120
max_runs = 5
tracking = {{ notify = "all" }}

[schedules.team]
scouts = [{{domain = "compiler", role = "explore"}}, {{domain = "tools", role = "explore"}}]

[schedules.team.exploration]
{sharing}

[schedules.team.patrol]
runs_per_cycle = 5
recheck_after_secs = 3600

[schedules.team.patrol.planning]
min_interval_secs = 60
max_interval_secs = 240
"#
    )
}

fn configure(sandbox: &Sandbox, teams: &[String]) -> Result<()> {
    sandbox.write_file(
        &sandbox.config_dir().join("server.toml"),
        format!(
            "[collaboration]\nspawn = [\"explore\", \"skill\"]\n{}",
            teams.concat()
        ),
    )
}

fn messages(calls: &[Value], task: &str) -> Vec<String> {
    assert_eq!(calls.len(), 5);
    calls
        .iter()
        .enumerate()
        .map(|(index, call)| {
            let profile = if index < 3 {
                SubAgentProfile::EXPLORE
            } else {
                SubAgentProfile::SKILL
            };
            let messages = call["messages"].to_string();
            assert!(messages.contains(profile.system_prompt));
            assert!(messages.contains(task));
            assert!(!messages.contains(PARENT));
            assert_eq!(
                messages.contains("Explore a new research direction"),
                index == 2
            );
            // Exploration must use the same read-only tool ceiling as the surveys.
            for tool in call["tools"].as_array().into_iter().flatten() {
                let name = tool["function"]["name"].as_str().unwrap();
                assert!(
                    profile
                        .tool_policy
                        .allowed_tools
                        .unwrap()
                        .iter()
                        .any(|t| t.as_str() == name),
                    "unexpected tool for {}: {name}",
                    profile.name
                );
            }
            messages
        })
        .collect()
}

fn queue_cycle(
    mock: &MockProvider,
    initial: &[Value],
    candidate: &Value,
    confirmed: bool,
    report: &str,
) {
    let survey = json!({"findings":initial,"leads":[]});
    let discovery = json!({"findings":[candidate]});
    mock.queue_json_replies([
        survey.clone(),
        survey,
        discovery.clone(),
        if confirmed {
            discovery
        } else {
            json!({"findings":[]})
        },
        json!({"report":report,"proposals":[]}),
    ]);
}

fn checked_cycle(
    sandbox: &Sandbox,
    mock: &MockProvider,
    bin: &Path,
    id: &str,
    candidate: &Value,
) -> Result<Value> {
    // Hold the first request that sees the new claim. The daemon must
    // have committed the review attempt without publishing the candidate.
    let key = candidate["key"].as_str().unwrap();
    let check = mock.hold_request(candidate["summary"].as_str().unwrap());
    let daemon = start(sandbox, bin)?;
    let pending = check.recv_timeout(Duration::from_secs(15))?;
    let snapshot = inspect(sandbox, &["show", id])?;
    assert_eq!(snapshot["state"], "running", "{snapshot}");
    assert_eq!(snapshot["attempts"], 4);
    assert_eq!(snapshot["active"][0]["work"]["kind"], "verify_discovery");
    assert_eq!(snapshot["active"][0]["work"]["key"], key);
    assert!(snapshot["team"]["knowledge"][key].is_null());
    assert!(snapshot["latest_change"].is_null());
    let inbox = inspect(sandbox, &["inbox"])?;
    assert!(
        inbox
            .as_array()
            .unwrap()
            .iter()
            .all(|alert| alert["id"] != id)
    );
    pending.send()?;
    let row = wait_success(sandbox, id, "finished", 5)?;
    stop(daemon);
    let work = &row["history"][2]["attempt"]["work"];
    assert_eq!(work["kind"], "explore");
    assert!(matches!(
        work["domain"].as_str(),
        Some("compiler" | "tools")
    ));
    let team = &row["team"];
    assert_eq!(team["remaining"], 0);
    assert_eq!(team["usage"]["requests"], 5);
    assert_eq!(team["usage"]["tokens"], 30);
    Ok(row)
}

fn run_source(
    sandbox: &Sandbox,
    mock: &MockProvider,
    bin: &Path,
    confirmed: bool,
) -> Result<Value> {
    let initial = json!({"key":"release","summary":ORIGINAL,
        "url":"https://example.org/releases","priority":"normal"});
    let candidate = json!({"key":"wire-format","summary":NOVEL,
        "url":SOURCE_URL,"priority":"high"});
    queue_cycle(
        mock,
        std::slice::from_ref(&initial),
        &candidate,
        confirmed,
        REPORT,
    );
    let row = checked_cycle(sandbox, mock, bin, "discovery", &candidate)?;
    assert_eq!(
        row["history"][2]["attempt"]["work"]["seed"]["key"],
        "release"
    );
    let team = &row["team"];
    assert_eq!(team["completion"]["report"], REPORT);
    let outcome = if confirmed { "verified" } else { "unconfirmed" };
    assert_eq!(team["exploration"]["latest"]["outcome"], outcome);
    assert_eq!(team["cycles"][0]["exploration"]["outcome"], outcome);
    assert_eq!(team["exploration"]["window"]["attempted"], 1);
    assert_eq!(
        team["exploration"]["window"]["verified"],
        usize::from(confirmed)
    );
    assert_eq!(team["knowledge"]["release"]["current"], initial);
    if confirmed {
        assert_eq!(team["knowledge"]["wire-format"]["current"], candidate);
    } else {
        assert!(team["knowledge"]["wire-format"].is_null());
    }
    let inbox = inspect(sandbox, &["inbox"])?;
    assert_eq!(inbox.as_array().unwrap().len(), 1);
    for batch in [&row["latest_change"]["findings"], &inbox[0]["findings"]] {
        let findings = batch.as_array().unwrap();
        assert_eq!(findings.len(), 1 + usize::from(confirmed));
        assert!(findings.contains(&initial));
        assert_eq!(findings.contains(&candidate), confirmed);
    }

    let calls = streamed(mock);
    let prompts = messages(&calls[1..], TASK);
    assert!(prompts[..3].iter().all(|p| !p.contains(NOVEL)));
    check_evidence(&prompts[2], ORIGINAL);
    check_evidence(&prompts[3], NOVEL);
    assert!(!prompts[3].contains(ORIGINAL));
    check_evidence(&prompts[4], ORIGINAL);
    if confirmed {
        check_evidence(&prompts[4], NOVEL);
    } else {
        assert!(!prompts[4].contains(NOVEL));
    }
    Ok(row)
}

fn exploration_cycle(confirmed: bool) -> Result<()> {
    let _serial = crate::support::serial();
    let mock = MockProvider::with_response(ANSWER)?;
    let sandbox = Sandbox::new()?;
    let bin = crate::support::binary_path()?;
    let session = seed_parent(&sandbox, &mock, &bin)?;
    configure(&sandbox, &[team(&session, "discovery", TASK, true, "")])?;
    run_source(&sandbox, &mock, &bin, confirmed)?;
    Ok(())
}

#[test]
fn independent_review_promotes_a_new_finding_within_the_original_budget() -> Result<()> {
    exploration_cycle(true)
}

#[test]
fn an_unconfirmed_direction_stays_out_of_knowledge_alerts_and_report_evidence() -> Result<()> {
    exploration_cycle(false)
}

#[test]
fn subscriber_explores_one_shared_clue_and_verifies_its_own_discovery() -> Result<()> {
    let _serial = crate::support::serial();
    let mock = MockProvider::with_response(ANSWER)?;
    let sandbox = Sandbox::new()?;
    let bin = crate::support::binary_path()?;
    let session = seed_parent(&sandbox, &mock, &bin)?;
    let objective = "STUDY_ARCHIVE_COMPATIBILITY";
    let configure_pair = |enabled| {
        configure(
            &sandbox,
            &[
                team(&session, "discovery", TASK, true, "publish_verified = true"),
                team(
                    &session,
                    "consumer",
                    objective,
                    enabled,
                    r#"share_from = "discovery""#,
                ),
            ],
        )
    };
    configure_pair(false)?;
    let source = run_source(&sandbox, &mock, &bin, true)?;
    assert_eq!(source["session"], session);
    assert_eq!(inspect(&sandbox, &["show", "consumer"])?["state"], "paused");

    // Both local surveys return empty. Only the publisher's committed
    // discovery can give this team a direction after the daemon restarts.
    configure_pair(true)?;
    let local = json!({"key":"archive-codec", "summary":"LOCAL_CODEC_FINDING",
        "url":"https://example.edu/archive", "priority":"normal"});
    queue_cycle(&mock, &[], &local, true, "CONSUMER_REPORT");
    let row = checked_cycle(&sandbox, &mock, &bin, "consumer", &local)?;
    assert_eq!(row["session"], session);
    let team = &row["team"];
    let receipt = &team["exploration"]["latest"];
    assert_eq!(receipt["outcome"], "verified");
    assert_eq!(receipt["seed"]["key"], "wire-format");
    assert_eq!(receipt["seed"]["origin"]["schedule"], "discovery");
    assert_eq!(receipt["seed"]["origin"]["attempt"], source["attempts"]);
    assert_eq!(team["knowledge"].as_object().unwrap().len(), 1);
    assert_eq!(team["knowledge"]["archive-codec"]["current"], local);
    assert_eq!(row["latest_change"]["findings"], json!([local]));
    assert_eq!(team["completion"]["report"], "CONSUMER_REPORT");
    let inbox = inspect(&sandbox, &["inbox"])?;
    let alerts = inbox.as_array().unwrap();
    assert_eq!(alerts.len(), 2);
    let alert = alerts.iter().find(|a| a["id"] == "consumer").unwrap();
    assert_eq!(alert["findings"], json!([local]));
    let publisher = inspect(&sandbox, &["show", "discovery"])?;
    assert_eq!(publisher["history"], source["history"]);
    assert_eq!(publisher["attempts"], 5);

    // Only provenance survives in the consumer's receipt. The originating
    // summary and URL are confined to the one authorized exploration prompt.
    let calls = streamed(&mock);
    assert_eq!(calls.len(), 11);
    let prompts = messages(&calls[6..], objective);
    let record = row.to_string();
    for private in [TASK, ORIGINAL, REPORT, "https://example.org/releases"] {
        assert!(prompts.iter().all(|prompt| !prompt.contains(private)));
        assert!(!record.contains(private));
    }
    for clue in [NOVEL, SOURCE_URL] {
        assert!(!record.contains(clue));
    }
    for clue in ["wire-format", NOVEL, SOURCE_URL] {
        check_evidence(&prompts[2], clue);
        for (index, prompt) in prompts.iter().enumerate() {
            assert_eq!(prompt.contains(clue), index == 2);
        }
    }
    check_evidence(&prompts[3], "LOCAL_CODEC_FINDING");
    check_evidence(&prompts[4], "LOCAL_CODEC_FINDING");
    Ok(())
}
