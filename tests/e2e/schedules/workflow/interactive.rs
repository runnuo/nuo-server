use super::*;

const SUCCESS: &str = "A1: reorder 3 units";
const PROBE: &str = "CHECK_UPDATED_WORKFLOW_GRANT";

struct Turn {
    calls: Vec<Value>,
    receipt: String,
    failed: bool,
}

impl Turn {
    fn check(&self, roles: &[&str], failed: bool, text: &str) {
        assert_eq!(self.calls.len(), roles.len() + 2, "{}", self.receipt);
        assert_eq!(self.failed, failed, "{}", self.receipt);
        assert!(self.receipt.contains(text), "{}", self.receipt);
        for (call, role) in self.calls[1..].iter().zip(roles) {
            assert!(call["messages"].to_string().contains(role));
            assert!(call["tools"].as_array().is_none_or(Vec::is_empty));
        }
    }
}

fn invoke(desk: &Desk, workflow: &str, target: u32, max_tasks: Value) -> Result<Turn> {
    let f = &desk.f;
    let before = streamed(&f.mock).len();
    f.mock.first_tool_call("run_workflow", json!({
        "workflow":workflow,"objective":"Check A1","settings":{"target":target},"max_tasks":max_tasks
    }));
    let reply = f
        .cli()
        .args([
            "--headless",
            "--role",
            &desk.parent,
            "-p",
            "Check A1",
            "--json",
        ])
        .success()?;
    let failed = String::from_utf8(reply.stdout)?
        .lines()
        .map(serde_json::from_str::<Value>)
        .collect::<serde_json::Result<Vec<_>>>()?
        .into_iter()
        .find(|e| e["type"] == "tool_result" && e["name"] == "run_workflow")
        .and_then(|e| e["failed"].as_bool())
        .ok_or("missing workflow outcome")?;
    let mut calls = streamed(&f.mock).split_off(before);
    calls.retain(|c| !c["messages"].to_string().contains(PROBE));
    let report = calls.last().ok_or("missing workflow response")?;
    let receipt = report["messages"]
        .as_array()
        .ok_or("missing transcript")?
        .iter()
        .rev()
        .find(|m| m["role"] == "tool")
        .and_then(|m| m["content"].as_str())
        .ok_or("missing tool receipt")?
        .to_owned();
    Ok(Turn {
        calls,
        receipt,
        failed,
    })
}

#[test]
#[ignore = "requires NUO_TEST_WORKFLOW_EXT"]
fn installed_workflow_dispatches_only_the_validated_shortfall() -> Result<()> {
    let _serial = crate::support::serial();
    let desk = Desk::install()?;
    desk.configure(&desk.config())?;
    desk.route();
    let daemon = desk.f.start()?;
    let turn = invoke(&desk, WORKFLOW, 20, json!(2))?;
    turn.check(&[PLANNER, REVIEWER], false, SUCCESS);
    for call in &turn.calls[1..3] {
        let messages = call["messages"].to_string();
        assert!(messages.contains("available=17 target=20"), "{messages}");
        assert!(!messages.contains("Stock checked") && !messages.contains("REORDER_COORDINATOR"));
    }
    assert!(turn.calls[2]["messages"].to_string().contains("reorder 3"));
    let skip = invoke(&desk, &desk.digest, 15, json!(1))?;
    skip.check(&[], false, "A1: no reorder needed");
    assert!(skip.receipt.contains("0 task(s)"));
    stop(daemon);
    Ok(())
}

#[test]
#[ignore = "requires NUO_TEST_WORKFLOW_EXT"]
fn rejected_lookup_cannot_launch_a_planner() -> Result<()> {
    let _serial = crate::support::serial();
    let desk = Desk::install()?;
    let config = desk.config();
    let (grants, _) = config
        .split_once("delegated_tools")
        .ok_or("missing tool grant")?;
    desk.configure(grants)?;
    desk.route();
    let daemon = desk.f.start()?;
    invoke(&desk, WORKFLOW, 20, json!(2))?.check(&[], true, "Stock lookup unavailable");
    stop(daemon);
    Ok(())
}

#[test]
#[ignore = "requires NUO_TEST_WORKFLOW_EXT"]
fn invalid_and_exhausted_task_budgets_cannot_complete_a_review() -> Result<()> {
    let _serial = crate::support::serial();
    let desk = Desk::install()?;
    desk.configure(&desk.config())?;
    desk.route();
    let daemon = desk.f.start()?;
    invoke(&desk, WORKFLOW, 20, json!(1))?.check(&[PLANNER], true, "Reorder task budget exhausted");
    invoke(&desk, WORKFLOW, 20, json!(0))?.check(&[], true, "max_tasks");
    stop(daemon);
    Ok(())
}

enum Change {
    RevokeReviewer,
    WithdrawWorkflow,
    WithdrawDuringReview,
    InstallSecondRevision,
}

fn install_second(desk: &Desk) -> Result<String> {
    let f = &desk.f;
    let source = std::env::var("NUO_TEST_WORKFLOW_EXT")?;
    plugin(f, &["pack", &source, "--out", "dist"])?;
    let dir = "dist/reorder-desk";
    for file in ["plugin.toml", "workflows/reorder-plan/plugin.toml"] {
        let path = f.sandbox.workspace().join(dir).join(file);
        let text = std::fs::read_to_string(&path)?;
        f.sandbox
            .write_file(&path, text.replace("1.0.0", "1.1.0"))?;
    }
    let (_, _, digest) = activate(f, dir)?;
    assert_ne!(digest, desk.digest);
    Ok(digest)
}

fn change_during_run(change: Change) -> Result<()> {
    let desk = Desk::install()?;
    let config = desk.config();
    let by_name = matches!(change, Change::InstallSecondRevision);
    desk.configure(&if by_name {
        config.replace(&desk.digest, WORKFLOW)
    } else {
        config.clone()
    })?;
    desk.route();
    let daemon = desk.f.start()?;
    let in_review = matches!(change, Change::WithdrawDuringReview);
    let pending = desk
        .f
        .mock
        .hold_request(if in_review { REVIEWER } else { PLANNER });
    let mut second = None;
    let outcome = std::thread::scope(|scope| -> Result<Turn> {
        let turn = scope.spawn(|| invoke(&desk, WORKFLOW, 20, json!(2)));
        let held = pending.recv_timeout(Duration::from_secs(15))?;
        match change {
            Change::RevokeReviewer => {
                plugin(&desk.f, &["revoke", "agent", &desk.reviewer])?;
            }
            Change::WithdrawWorkflow | Change::WithdrawDuringReview => {
                desk.configure(&config.replace(&format!("[\"{}\"]", desk.digest), "[]"))?;
                // An independent session observes the same live config. Wait for
                // removal from its schema before releasing the active child.
                crate::support::eventually(Duration::from_secs(15), || {
                    desk.f.turn(&desk.parent, PROBE).ok()?;
                    let calls = streamed(&desk.f.mock);
                    let call = calls.last()?;
                    (call["messages"].to_string().contains(PROBE)
                        && call["tools"].to_string().contains("spawn_agent")
                        && !call["tools"].to_string().contains("run_workflow"))
                    .then_some(())
                })?;
            }
            Change::InstallSecondRevision => second = Some(install_second(&desk)?),
        }
        held.send()?;
        turn.join().unwrap()
    })?;
    stop(daemon);
    let reason = if matches!(change, Change::RevokeReviewer) {
        "Reorder not approved"
    } else {
        "no longer authorized"
    };
    if in_review {
        outcome.check(&[PLANNER, REVIEWER], true, reason);
    } else {
        outcome.check(&[PLANNER], true, reason);
    }
    assert!(!outcome.receipt.contains(SUCCESS));
    if let Some(second) = second {
        desk.configure(&config)?;
        let daemon = desk.f.start()?;
        invoke(&desk, &second, 20, json!(2))?.check(&[], true, "not authorized");
        invoke(&desk, &desk.digest, 20, json!(2))?.check(&[PLANNER, REVIEWER], false, SUCCESS);
        stop(daemon);
    }
    Ok(())
}

#[test]
#[ignore = "requires NUO_TEST_WORKFLOW_EXT"]
fn revoked_reviewer_cannot_receive_the_planners_proposal() -> Result<()> {
    let _serial = crate::support::serial();
    change_during_run(Change::RevokeReviewer)
}

#[test]
#[ignore = "requires NUO_TEST_WORKFLOW_EXT"]
fn withdrawing_a_running_workflow_prevents_the_next_dispatch() -> Result<()> {
    let _serial = crate::support::serial();
    change_during_run(Change::WithdrawWorkflow)
}

#[test]
#[ignore = "requires NUO_TEST_WORKFLOW_EXT"]
fn revocation_during_the_last_task_blocks_the_success_report() -> Result<()> {
    let _serial = crate::support::serial();
    change_during_run(Change::WithdrawDuringReview)
}

#[test]
#[ignore = "requires NUO_TEST_WORKFLOW_EXT"]
fn new_revision_invalidates_a_logical_grant_but_not_an_exact_pin() -> Result<()> {
    let _serial = crate::support::serial();
    change_during_run(Change::InstallSecondRevision)
}
