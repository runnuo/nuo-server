//! The installed team compares supplied excerpts. Its separate source-audit
//! workflow also checks two actual reads before committing a verified report.
mod audit;

use super::*;
use crate::knowledge::Fixture;
use nuo_protocol::{PluginAdmission, PluginInventory};

const INVESTIGATOR: &str = "SOURCE_REVIEW_INVESTIGATOR";
const REVIEWER: &str = "SOURCE_REVIEW_REVIEWER";
const ANNOUNCEMENT: &str = "https://example.org/announcement";
const MIGRATION: &str = "https://example.org/migration";
const VERDICT: &str = "The correction sets v3 as the default.";
const REPORT: &str = "Default v3 per https://example.org/migration. The removal date is disputed.";

fn plugin(f: &Fixture, args: &[&str]) -> Result<Vec<u8>> {
    Ok(Cli::new(&crate::server_binary(), &f.sandbox)
        .arg("plugin")
        .args(args.iter().copied())
        .success()?
        .stdout)
}

fn activate(f: &Fixture, members: &[(&str, &str)]) -> Result<(String, PluginInventory)> {
    let path = std::env::var("NUO_TEST_RESEARCH_EXT")?;
    let checked: Value = serde_json::from_slice(&plugin(f, &["check", &path])?)?;
    let revision = checked["digest"].as_str().ok_or("missing digest")?;
    plugin(f, &["install", &path])?;
    for (kind, member) in members {
        plugin(f, &["activate", revision, kind, member])?;
    }
    let inventory = serde_json::from_slice(&plugin(f, &["list", "--json"])?)?;
    Ok((revision.to_owned(), inventory))
}

fn install(f: &Fixture) -> Result<(String, String)> {
    let (revision, inventory) = activate(f, &[("agents", "investigator"), ("agents", "reviewer")])?;
    let role = |name: &str| -> Result<String> {
        let entry = inventory
            .entries
            .iter()
            .find(|e| {
                e.origin.as_ref().is_some_and(|o| {
                    o.extension == "source-review" && o.revision == revision && o.member == name
                })
            })
            .ok_or("missing installed research role")?;
        assert_eq!(entry.admission, PluginAdmission::NotRequired);
        Ok(entry.id.clone())
    };
    Ok((role("investigator")?, role("reviewer")?))
}

fn finding(key: &str, summary: &str, url: &str) -> Value {
    json!({"key":key,"summary":summary,"url":url,"priority":"normal"})
}

// Match the actual assignment, independent of the order of concurrent requests.
fn reply(body: &str) -> Option<Value> {
    let survey = |url, format, removal| {
        json!({
            "findings":[finding("format", format, url), finding("removal", removal, url)],
            "leads":[],
        })
    };
    let answer = if body.contains(r#"first survey of domain \"announcement\""#) {
        survey(
            ANNOUNCEMENT,
            "ANNOUNCED_DEFAULT_V2",
            "ANNOUNCED_REMOVAL_JUNE",
        )
    } else if body.contains(r#"first survey of domain \"migration\""#) {
        survey(MIGRATION, "CORRECTED_DEFAULT_V3", "GUIDE_REMOVAL_JULY")
    } else if body.contains(r#"Check only the subject with key \"format\""#) {
        json!({"findings":[finding("format", VERDICT, MIGRATION)]})
    } else if body.contains(r#"Check only the subject with key \"removal\""#) {
        json!({"findings":[]})
    } else if body.contains("Write the final report for the owner") {
        json!({"report":REPORT})
    } else {
        return None;
    };
    Some(json!({"role":"assistant","content":answer.to_string()}))
}

#[test]
#[ignore = "requires NUO_TEST_RESEARCH_EXT"]
fn installed_team_reviews_conflicting_sources_in_parallel() -> Result<()> {
    let _serial = crate::support::serial();
    let f = Fixture::empty()?;
    let daemon = f.start()?;
    let session = seed_session(&f.sandbox, &f.bin)?;
    let (investigator, reviewer) = install(&f)?;
    assert_ne!(investigator, reviewer);
    crate::stop(daemon);
    f.sandbox.write_file(
        &f.sandbox.config_dir().join("server.toml"),
        format!(r#"
[collaboration]
spawn = ["{investigator}", "{reviewer}"]
[[schedules]]
id = "research"
session = "{session}"
role = "{reviewer}"
prompt = """
Compare the default format (key format) and old format removal date (key removal).
Announcement ({ANNOUNCEMENT}): default v2, removal in June.
Migration guide ({MIGRATION}): correction to the default only, now v3. Removal in July.
Use only these supplied excerpts. Leave any unresolved dates open.
"""
max_runs = 5
tracking = {{ notify = "all" }}
[schedules.team]
scouts = [{{domain = "announcement", role = "{investigator}"}}, {{domain = "migration", role = "{investigator}"}}]
"#),
    )?;
    f.mock.set_stream_router(reply);
    let first = f.mock.hold_request(INVESTIGATOR);
    let daemon = f.start()?;
    let held = first.recv_timeout(Duration::from_secs(15))?;
    // One investigator has finished while the first reply is still withheld.
    // No review, report or notification is allowed on this partial evidence.
    let partial = wait_for(&f.sandbox, "research", |row| {
        row["history"].as_array().is_some_and(|h| !h.is_empty())
    })?;
    assert_eq!(partial["attempts"], 2);
    assert_eq!(partial["active"].as_array().unwrap().len(), 1);
    assert_eq!(partial["history"][0]["outcome"], "succeeded");
    assert_eq!(streamed(&f.mock).len(), 3);
    assert_eq!(inspect(&f.sandbox, &["inbox"])?, json!([]));
    held.send()?;
    let row = wait_success(&f.sandbox, "research", "finished", 5)?;
    crate::stop(daemon);

    let team = &row["team"];
    assert_eq!(team["remaining"], 0);
    assert_eq!(team["completion"]["report"], REPORT);
    let board = &team["board"];
    let accepted = finding("format", VERDICT, MIGRATION);
    assert_eq!(board["format"]["status"], "resolved");
    assert_eq!(board["format"]["conclusion"], accepted);
    assert_eq!(board["removal"]["review"]["outcome"], "succeeded");
    assert_eq!(board["removal"]["status"], "disputed");
    assert!(board["removal"]["conclusion"].is_null());
    for key in ["format", "removal"] {
        let claims = board[key]["claims"].as_array().unwrap();
        assert_eq!(claims.len(), 2);
        for (domain, url) in [("announcement", ANNOUNCEMENT), ("migration", MIGRATION)] {
            assert!(
                claims
                    .iter()
                    .any(|c| c["domain"] == domain && c["finding"]["url"] == url)
            );
        }
    }
    let inbox = inspect(&f.sandbox, &["inbox"])?;
    assert_eq!(inbox.as_array().unwrap().len(), 1);
    assert_eq!(inbox[0]["findings"], json!([accepted]));
    assert_eq!(inbox[0]["completion"]["report"], REPORT);

    let calls = streamed(&f.mock);
    assert_eq!(calls.len(), 6);
    for (index, call) in calls[1..].iter().enumerate() {
        let messages = call["messages"].to_string();
        assert_eq!(messages.contains(INVESTIGATOR), index < 2);
        assert_eq!(messages.contains(REVIEWER), index >= 2);
        assert!(!messages.contains(PARENT));
        assert!(call["tools"].is_null() || call["tools"] == json!([]));
        // Checks see just their assigned pair. Synthesis gets the reviewed
        // conclusion alongside the two explicitly unresolved claims.
        let format_review = messages.contains(r#"Check only the subject with key \"format\""#);
        for (visible, pair) in [
            (
                format_review,
                ["ANNOUNCED_DEFAULT_V2", "CORRECTED_DEFAULT_V3"],
            ),
            (
                index >= 2 && !format_review,
                ["ANNOUNCED_REMOVAL_JUNE", "GUIDE_REMOVAL_JULY"],
            ),
        ] {
            for claim in pair {
                if visible {
                    check_evidence(&messages, claim);
                } else {
                    assert!(!messages.contains(claim));
                }
            }
        }
        if index == 4 {
            check_evidence(&messages, VERDICT);
            assert!(messages.contains("conflicting_claims"));
        } else {
            assert!(!messages.contains(VERDICT));
        }
    }
    Ok(())
}
