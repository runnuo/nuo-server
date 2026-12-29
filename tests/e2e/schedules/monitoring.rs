//! The operator installs both patrol roles. No fixture-local roles or runtime IDs.
use super::*;
use crate::{
    knowledge::Fixture,
    support::{ChildGuard, mock::PendingResponse},
};
use nuo_protocol::{PluginAdmission, PluginInventory};

const TASK: &str = "RELEASE_PATROL_TASK";
const OBSERVER: &str = "RELEASE_PATROL_OBSERVER";
const REVIEWER: &str = "RELEASE_PATROL_REVIEWER";

struct Patrol {
    f: Fixture,
    session: String,
    observer: String,
    reviewer: String,
}

fn plugin(f: &Fixture, args: &[&str]) -> Result<Vec<u8>> {
    Ok(Cli::new(&crate::server_binary(), &f.sandbox)
        .arg("plugin")
        .args(args.iter().copied())
        .success()?
        .stdout)
}

fn inventory(f: &Fixture) -> Result<PluginInventory> {
    Ok(serde_json::from_slice(&plugin(f, &["list", "--json"])?)?)
}

impl Patrol {
    fn install() -> Result<Self> {
        let f = Fixture::empty()?;
        let daemon = f.start()?;
        let session = seed_session(&f.sandbox, &f.bin)?;
        let path = std::env::var("NUO_TEST_MONITORING_EXT")?;
        let checked: Value = serde_json::from_slice(&plugin(&f, &["check", &path])?)?;
        let revision = checked["digest"].as_str().ok_or("missing digest")?;
        plugin(&f, &["install", &path])?;
        for name in ["observer", "reviewer"] {
            plugin(&f, &["activate", revision, "agents", name])?;
        }
        let installed = inventory(&f)?;
        let role = |name: &str| -> Result<String> {
            let entry = installed
                .entries
                .iter()
                .find(|entry| {
                    entry.origin.as_ref().is_some_and(|o| {
                        o.extension == "release-patrol"
                            && o.revision == revision
                            && o.member == name
                    })
                })
                .ok_or("missing installed patrol role")?;
            assert_eq!(entry.admission, PluginAdmission::NotRequired);
            Ok(entry.id.clone())
        };
        let observer = role("observer")?;
        let reviewer = role("reviewer")?;
        assert_ne!(observer, reviewer);
        crate::stop(daemon);
        Ok(Self {
            f,
            session,
            observer,
            reviewer,
        })
    }

    fn plan(&self, anchor: jiff::Timestamp, limit: u32, allow_review: bool) -> Result<()> {
        let anchor = jiff::Timestamp::new(anchor.as_second(), 0)?;
        let Self {
            f,
            session,
            observer,
            reviewer,
        } = self;
        let mut grants = vec![observer];
        if allow_review {
            grants.push(reviewer);
        }
        f.sandbox.write_file(
            &f.sandbox.config_dir().join("server.toml"),
            format!(
                r#"
[collaboration]
spawn = {grants:?}

[[schedules]]
id = "patrol"
session = "{session}"
role = "{reviewer}"
prompt = "{TASK} Compare compiler and tools release notes for https://example.org/releases."
at = "{anchor}"
every_secs = 60
max_runs = {limit}
tracking = {{ notify = "all" }}

[schedules.team]
scouts = [{{domain = "compiler", role = "{observer}"}}, {{domain = "tools", role = "{observer}"}}]

[schedules.team.patrol]
runs_per_cycle = 4
recheck_after_secs = 1
"#
            ),
        )
    }

    // Wait for a durable receipt alongside a request whose response we control.
    fn partial_wave(
        &self,
        anchor: jiff::Timestamp,
    ) -> Result<(ChildGuard, PendingResponse, Value)> {
        self.plan(anchor, 4, true)?;
        let mut delayed = survey("HELD_OBSERVATION");
        delayed["findings"][0]["key"] = json!("tooling");
        self.f.mock.queue_json_replies([
            delayed,
            survey("COMMITTED_OBSERVATION"),
            json!({"report":"RECOVERED_REPORT"}),
        ]);
        let pending = self.f.mock.hold_request(TASK);
        let daemon = self.f.start()?;
        let held = pending.recv_timeout(Duration::from_secs(15))?;
        let snapshot = wait_for(&self.f.sandbox, "patrol", |row| {
            row["history"].as_array().is_some_and(|h| h.len() == 1)
                && row["active"].as_array().is_some_and(|a| a.len() == 1)
        })?;
        assert_eq!(snapshot["state"], "running");
        assert_eq!(snapshot["attempts"], 2);
        assert_eq!(snapshot["history"][0]["outcome"], "succeeded");
        Ok((daemon, held, snapshot))
    }

    fn check_calls(&self, count: usize, review: &[usize]) -> Vec<String> {
        let calls = streamed(&self.f.mock);
        assert_eq!(calls.len(), count + 1);
        calls
            .into_iter()
            .enumerate()
            .skip(1)
            .map(|(index, call)| {
                let messages = call["messages"].to_string();
                assert!(messages.contains(TASK));
                assert_eq!(messages.contains(OBSERVER), !review.contains(&index));
                assert_eq!(messages.contains(REVIEWER), review.contains(&index));
                assert!(call["tools"].is_null() || call["tools"] == json!([]));
                assert!(!messages.contains(PARENT));
                assert!(!messages.contains("FIRST_REPORT"));
                messages
            })
            .collect()
    }
}

fn survey(summary: &str) -> Value {
    json!({"findings":[{"key":"release", "summary":summary,
        "url":"https://example.org/releases", "priority":"normal"}], "leads":[]})
}

fn check_partial(row: &Value, snapshot: &Value, outcome: &str) {
    let history = row["history"].as_array().unwrap();
    assert!(history.contains(&snapshot["history"][0]));
    assert!(
        history
            .iter()
            .any(|h| h["attempt"] == snapshot["active"][0] && h["outcome"] == outcome)
    );
}

#[test]
#[ignore = "requires NUO_TEST_MONITORING_EXT"]
fn installed_patrol_rechecks_expired_evidence_on_its_original_clock() -> Result<()> {
    let _serial = crate::support::serial();
    let p = Patrol::install()?;
    let f = &p.f;
    let original = survey("ORIGINAL_OBSERVATION");
    let updated = survey("UPDATED_OBSERVATION");
    f.mock.queue_json_replies([
        original.clone(),
        original.clone(),
        json!({"report":"FIRST_REPORT"}),
    ]);
    let anchor = jiff::Timestamp::new(jiff::Timestamp::now().as_second() - 48, 0)?;
    let next_slot = jiff::Timestamp::new(anchor.as_second() + 60, 0)?;
    p.plan(anchor, 7, true)?;
    let daemon = f.start()?;
    let first = wait_success(&f.sandbox, "patrol", "waiting", 3)?;
    crate::stop(daemon);
    assert_eq!(first["next_due"], json!(next_slot));
    assert_eq!(first["team"]["remaining"], 4);
    assert_eq!(first["team"]["completion"]["report"], "FIRST_REPORT");

    // Both observers omit the old key. The host reserves a separate recheck
    // and a report, with the same fixed lifetime budget after restart.
    let empty = json!({"findings":[],"leads":[]});
    f.mock.queue_json_replies([
        empty.clone(),
        empty,
        json!({"findings":updated["findings"]}),
        json!({"report":"SECOND_REPORT"}),
    ]);
    let daemon = f.start()?;
    let row = wait_success(&f.sandbox, "patrol", "finished", 7)?;
    crate::stop(daemon);
    let team = &row["team"];
    assert_eq!(team["remaining"], 0);
    assert_eq!(team["cycles_completed"], 2);
    assert_eq!(team["cycles"][1], first["team"]["cycles"][0]);
    assert_eq!(team["completion"]["report"], "SECOND_REPORT");
    assert_eq!(
        team["knowledge"]["release"]["current"],
        updated["findings"][0]
    );
    assert_eq!(
        team["knowledge"]["release"]["previous"],
        original["findings"][0]
    );
    let history = row["history"].as_array().unwrap();
    assert_eq!(history.len(), 4);
    for entry in history {
        assert_eq!(entry["outcome"], "succeeded", "{entry}");
        let started: jiff::Timestamp = serde_json::from_value(entry["attempt"]["started"].clone())?;
        assert!(started >= next_slot);
    }
    let inbox = inspect(&f.sandbox, &["inbox"])?;
    assert_eq!(inbox.as_array().unwrap().len(), 2);
    assert_eq!(inbox[0]["attempt"], 7);
    assert_eq!(inbox[1]["attempt"], 3);
    inspect(&f.sandbox, &["ack", "patrol", "3"])?;
    assert_eq!(inspect(&f.sandbox, &["inbox"])?, json!([inbox[0]]));
    inspect(&f.sandbox, &["ack", "patrol", "7"])?;
    assert_eq!(inspect(&f.sandbox, &["inbox"])?, json!([]));

    let calls = p.check_calls(7, &[3, 6, 7]);
    for messages in &calls[2..6] {
        check_evidence(messages, "ORIGINAL_OBSERVATION");
    }
    check_evidence(&calls[6], "UPDATED_OBSERVATION");
    Ok(())
}

#[test]
#[ignore = "requires NUO_TEST_MONITORING_EXT"]
fn installed_patrol_recovers_a_partial_wave_without_replay() -> Result<()> {
    let _serial = crate::support::serial();
    let p = Patrol::install()?;
    let (daemon, held, snapshot) = p.partial_wave(jiff::Timestamp::now())?;
    drop(daemon);
    drop(held);
    let daemon = p.f.start()?;
    let row = wait_for(&p.f.sandbox, "patrol", |r| r["state"] == "finished")?;
    crate::stop(daemon);
    assert_eq!(row["attempts"], 3);
    check_partial(&row, &snapshot, "interrupted");
    assert_eq!(row["team"]["usage"]["incomplete"], true);
    assert_eq!(row["team"]["completion"]["report"], "RECOVERED_REPORT");
    let calls = p.check_calls(3, &[3]);
    check_evidence(&calls[2], "COMMITTED_OBSERVATION");
    assert!(!calls[2].contains("HELD_OBSERVATION"));
    Ok(())
}

#[test]
#[ignore = "requires NUO_TEST_MONITORING_EXT"]
fn withdrawing_the_reviewer_cancels_an_active_patrol() -> Result<()> {
    let _serial = crate::support::serial();
    let p = Patrol::install()?;
    let anchor = jiff::Timestamp::now();
    let (daemon, held, snapshot) = p.partial_wave(anchor)?;
    // Remove only the reviewer while one observer is still streaming.
    p.plan(anchor, 4, false)?;
    let row = wait_for(&p.f.sandbox, "patrol", |r| {
        r["state"] == "blocked" && r["history"].as_array().is_some_and(|h| h.len() == 2)
    })?;
    held.wait_for_close()?;
    assert_eq!(row["attempts"], 2);
    check_partial(&row, &snapshot, "cancelled");
    p.check_calls(2, &[]);
    p.plan(anchor, 4, true)?;
    let resumed = wait_for(&p.f.sandbox, "patrol", |r| r["state"] == "finished")?;
    crate::stop(daemon);
    check_partial(&resumed, &snapshot, "cancelled");
    assert_eq!(resumed["team"]["completion"]["report"], "RECOVERED_REPORT");
    let calls = p.check_calls(3, &[3]);
    check_evidence(&calls[2], "COMMITTED_OBSERVATION");
    assert!(!calls[2].contains("HELD_OBSERVATION"));
    Ok(())
}

#[test]
#[ignore = "requires NUO_TEST_MONITORING_EXT"]
fn revoked_reviewer_cannot_receive_patrol_evidence() -> Result<()> {
    let _serial = crate::support::serial();
    let p = Patrol::install()?;
    let (daemon, held, _) = p.partial_wave(jiff::Timestamp::now())?;
    let admission = || -> Result<PluginAdmission> {
        Ok(inventory(&p.f)?
            .entries
            .into_iter()
            .find(|e| e.id == p.reviewer)
            .ok_or("missing reviewer")?
            .admission)
    };
    plugin(&p.f, &["revoke", "agent", &p.reviewer])?;
    assert_eq!(admission()?, PluginAdmission::Revoked);
    held.send()?;
    let row = wait_for(&p.f.sandbox, "patrol", |r| r["state"] == "finished")?;
    assert_eq!(row["attempts"], 3, "{row}");
    assert_eq!(row["last_outcome"], "failed", "{row}");
    assert!(
        row["history"][0]["error"]
            .as_str()
            .is_some_and(|e| e.contains("lost admission")),
        "{row}"
    );
    assert_eq!(
        row["team"]["completion"]["reason"], "report_failed",
        "{row}"
    );
    assert!(row["team"]["completion"]["report"].is_null());
    crate::stop(daemon);
    let daemon = p.f.start()?;
    assert_eq!(admission()?, PluginAdmission::Revoked);
    plugin(&p.f, &["approve", "agent", &p.reviewer])?;
    assert_eq!(admission()?, PluginAdmission::NotRequired);
    crate::stop(daemon);
    p.check_calls(2, &[]);
    assert!(
        p.f.mock
            .requests()
            .iter()
            .all(|r| !r.body.contains(REVIEWER)
                && !r.body.contains("COMMITTED_OBSERVATION")
                && !r.body.contains("HELD_OBSERVATION"))
    );
    Ok(())
}
