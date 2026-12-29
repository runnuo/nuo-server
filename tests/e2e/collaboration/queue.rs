//! A scheduled planner and an interactive reviewer share the same parent
//! session's single slot. Keep the planner's response in our hands while the
//! CLI submits the review. Runtime tests also poll the semaphore wait directly.
use super::*;
use std::{
    io::{BufRead, BufReader},
    process::Stdio,
    sync::mpsc,
};

const WAIT: Duration = Duration::from_secs(15);
const PRIVATE: &str = "PRIVATE_COORDINATOR_HISTORY";
const TASK: &str = "REVIEW_WHEN_ADMITTED";
const FRESH_TASK: &str = "NEW_REVIEW_AFTER_APPROVAL";

fn submit(desk: &Desk, marker: &str) {
    desk.f.mock.first_tool_call(
        "spawn_agent",
        json!({
            "role":desk.reviewer, "description":"Check dispatch date",
            "prompt":format!("{marker} Is 2027-01-05 on or before 2027-01-06?")
        }),
    );
}

fn session(events: &[Value]) -> Result<&str> {
    events
        .iter()
        .find(|e| e["type"] == "session_init")
        .and_then(|event| event["session_id"].as_str())
        .ok_or_else(|| "no session".into())
}

fn admissions(desk: &Desk) -> Result<PluginAdmission> {
    Ok(inventory(&desk.f)?
        .entries
        .into_iter()
        .find(|e| e.id == desk.reviewer)
        .ok_or("missing reviewer")?
        .admission)
}

enum Change {
    Revoke,
    Replace,
}

fn exercise(change: Change) -> Result<()> {
    let desk = Desk::install()?;
    let f = &desk.f;
    f.sandbox.write_file(
        &f.sandbox.config_dir().join("agent.toml"),
        "[execution]\nmax_concurrent_agents = 1\n",
    )?;
    let daemon = f.start()?;
    let seed = desk.run(PRIVATE, false)?;
    let id = session(&seed)?;
    crate::stop(daemon);

    desk.configure(
        true,
        &format!(
            r#"
[[schedules]]
id = "occupy"
session = "{id}"
role = "{}"
prompt = "HOLD_PLANNER_SLOT"
at = "2025-01-01T00:00:00Z"
"#,
            desk.planner
        ),
    )?;
    let pending = f.mock.hold_request(PLANNER);
    let daemon = f.start()?;
    let held = pending.recv_timeout(WAIT)?;
    assert!(
        desk.calls().last().unwrap()["messages"]
            .to_string()
            .contains("HOLD_PLANNER_SLOT")
    );

    submit(&desk, TASK);
    let mut process = f
        .sandbox
        .command(&f.bin)
        .args([
            "--headless",
            "--role",
            &desk.parent,
            "--resume",
            "--json",
            "-p",
            "Request review",
        ])
        .stdout(Stdio::piped())
        .spawn()?;
    let stdout = process.stdout.take().ok_or("missing cli output")?;
    let mut cli = ChildGuard::new(process);
    let (send, lines) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            if send.send(line).is_err() {
                break;
            }
        }
    });
    let next = || -> Result<Value> { Ok(serde_json::from_str(&lines.recv_timeout(WAIT)??)?) };
    let mut events = Vec::new();
    loop {
        let event = next()?;
        let submitted = event["type"] == "tool_call" && event["name"] == "spawn_agent";
        events.push(event);
        if submitted {
            break;
        }
    }
    assert_eq!(session(&events)?, id);
    assert!(
        events.last().unwrap()["arguments"]
            .to_string()
            .contains(TASK)
    );
    assert!(cli.try_wait()?.is_none());
    assert_eq!(admissions(&desk)?, PluginAdmission::NotRequired);
    match change {
        Change::Revoke => {
            plugin(f, &["revoke", "agent", &desk.reviewer])?;
            assert_eq!(admissions(&desk)?, PluginAdmission::Revoked);
        }
        Change::Replace => {
            let path = f
                .sandbox
                .config_dir()
                .join("roles")
                .join(&desk.reviewer)
                .join("agent.toml");
            let original = std::fs::read_to_string(&path)?;
            assert!(original.contains(REVIEWER));
            f.sandbox
                .write_file(&path, original.replace(REVIEWER, "REPLACEMENT_REVIEWER"))?;
        }
    }
    held.send()?;
    loop {
        let event = next()?;
        let done = event["type"] == "round_completed";
        events.push(event);
        if done {
            break;
        }
    }
    let status = crate::support::eventually(WAIT, || cli.try_wait().ok().flatten())?;
    assert!(status.success());
    let calls = desk.calls();
    assert!(
        !calls.iter().any(|c| {
            let messages = c["messages"].to_string();
            messages.contains(REVIEWER) || messages.contains("REPLACEMENT_REVIEWER")
        }),
        "reviewer received a revoked request"
    );
    assert!(
        events.iter().any(|e| e["type"] == "tool_result"
            && e["name"] == "spawn_agent"
            && e["failed"] == true),
        "{events:?}"
    );
    let report = calls.last().unwrap()["messages"].to_string();
    assert!(report.contains("lost admission"), "{report}");

    if matches!(change, Change::Revoke) {
        // Owner re-approval permits a new call, never a replay of the denied one.
        plugin(f, &["approve", "agent", &desk.reviewer])?;
        assert_eq!(admissions(&desk)?, PluginAdmission::NotRequired);
        submit(&desk, FRESH_TASK);
        let restored = desk.run("Submit a new review", true)?;
        assert_eq!(session(&restored)?, id);
        let reviews: Vec<_> = desk
            .calls()
            .into_iter()
            .map(|c| c["messages"].to_string())
            .filter(|s| s.contains(REVIEWER))
            .collect();
        assert_eq!(reviews.len(), 1);
        assert!(reviews[0].contains(FRESH_TASK));
        assert!(!reviews[0].contains(TASK));
        assert!(!reviews[0].contains(PRIVATE));
    }
    crate::stop(daemon);
    Ok(())
}

#[test]
#[ignore = "requires NUO_TEST_COLLABORATION_EXT"]
fn queued_reviewer_loses_admission_until_owner_approval() -> Result<()> {
    let _serial = crate::support::serial();
    exercise(Change::Revoke)
}

#[test]
#[ignore = "requires NUO_TEST_COLLABORATION_EXT"]
fn queued_review_cannot_use_a_replaced_role() -> Result<()> {
    let _serial = crate::support::serial();
    exercise(Change::Replace)
}
