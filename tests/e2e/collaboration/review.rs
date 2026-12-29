//! Compare model-visible requests, including the receipts that actually
//! crossed each child boundary. The coordinator cannot see a child transcript.
use super::*;

const ORDER: &str = "R17";
const DATE: &str = "2027-01-05";
const DEADLINE: &str = "2027-01-06";
const BIN: &str = "PRIVATE_BIN_C7";
const MEMO: &str = "COORDINATOR_PRIVATE_MEMO";
const LOOKUP: &str = "lookup_dispatch";

fn last_receipt(call: &Value) -> Option<&str> {
    call["messages"]
        .as_array()?
        .iter()
        .rev()
        .find(|m| m["role"] == "tool")?["content"]
        .as_str()
}

fn tool_names(call: &Value) -> Vec<&str> {
    call["tools"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|tool| tool["function"]["name"].as_str().unwrap())
        .collect()
}

fn route(desk: &Desk) {
    let planner = desk.planner.clone();
    let reviewer = desk.reviewer.clone();
    desk.f.mock.set_stream_router(move |body| {
        let call: Value = serde_json::from_str(body).ok()?;
        let messages = call["messages"].to_string();
        let receipt = last_receipt(&call);
        let say = |text: &str| json!({"role":"assistant", "content":text});
        if messages.contains(PLANNER) {
            // Attempt the lookup even if the schema is absent. The denial
            // test checks the dispatch result as well as tool discovery.
            return Some(match receipt {
                None => MockProvider::tool_delta(LOOKUP, json!({"order":ORDER})),
                Some(r) if r.contains(DATE) && r.contains(BIN) => say(DATE),
                Some(_) => say("Dispatch date unavailable"),
            });
        }
        if messages.contains(REVIEWER) {
            return (messages.contains(DATE) && messages.contains(DEADLINE))
                .then(|| say("on time"));
        }
        if !messages.contains(COORDINATOR) {
            return None;
        }
        let (id, role, task) = match receipt {
            None => (
                "plan",
                &planner,
                format!("Return the dispatch date for {ORDER}."),
            ),
            Some(r) if r.contains("on time") => return Some(say(&format!("{DATE} on time"))),
            Some(r) if r.contains(DATE) => (
                "review",
                &reviewer,
                format!("Check {DATE} against {DEADLINE}."),
            ),
            Some(_) => return Some(say("Dispatch date unavailable")),
        };
        let mut delta = MockProvider::tool_delta(
            "spawn_agent",
            json!({"description":id, "role":role, "prompt":task}),
        );
        delta["tool_calls"][0]["id"] = json!(id);
        Some(delta)
    });
}

#[test]
#[ignore = "requires NUO_TEST_COLLABORATION_EXT"]
fn installed_roles_exchange_only_the_requested_summary() -> Result<()> {
    let _serial = crate::support::serial();
    let desk = Desk::install()?;
    route(&desk);
    let daemon = desk.f.start()?;
    let events = desk.run(
        &format!("Check {ORDER} against {DEADLINE}. Private note {MEMO}"),
        false,
    )?;
    crate::stop(daemon);

    let calls = desk.calls();
    let [root, plan, read, handoff, review, report] = calls.as_slice() else {
        panic!("expected six requests, got {}", calls.len());
    };
    let tools = root["tools"].as_array().unwrap();
    let spawn = tools
        .iter()
        .find(|t| t["function"]["name"] == "spawn_agent")
        .unwrap();
    let roles = spawn["function"]["parameters"]["properties"]["role"]["enum"]
        .as_array()
        .unwrap();
    assert_eq!(roles.len(), 2);
    assert!(roles.contains(&json!(desk.planner)) && roles.contains(&json!(desk.reviewer)));
    for parent in [root, handoff, report] {
        let text = parent["messages"].to_string();
        assert!(text.contains(COORDINATOR) && text.contains(MEMO));
        assert!(!text.contains(PLANNER) && !text.contains(REVIEWER) && !text.contains(BIN));
    }
    for worker in [plan, read] {
        let text = worker["messages"].to_string();
        assert!(text.contains(PLANNER) && text.contains(ORDER));
        assert!(!text.contains(COORDINATOR) && !text.contains(REVIEWER));
        assert!(!text.contains(MEMO) && !text.contains(DEADLINE));
        assert_eq!(tool_names(worker), [LOOKUP]);
    }
    assert!(!plan["messages"].to_string().contains(DATE));
    let note = last_receipt(read).ok_or("missing lookup receipt")?;
    assert!(note.contains(DATE) && note.contains(BIN));
    assert!(last_receipt(handoff).is_some_and(|s| s.contains(DATE)));
    let text = review["messages"].to_string();
    assert!(text.contains(REVIEWER) && text.contains(DATE) && text.contains(DEADLINE));
    for private in [PLANNER, COORDINATOR, MEMO, BIN, ORDER] {
        assert!(!text.contains(private), "reviewer received {private}");
    }
    assert!(tool_names(review).is_empty());
    assert!(last_receipt(report).is_some_and(|s| s.contains("on time")));
    assert!(events.iter().any(|event| event["type"] == "round_completed"
        && event["response"] == format!("{DATE} on time")));
    Ok(())
}

#[test]
#[ignore = "requires NUO_TEST_COLLABORATION_EXT"]
fn delegated_tool_is_unavailable_without_the_exact_grant() -> Result<()> {
    let _serial = crate::support::serial();
    let desk = Desk::install()?;
    desk.configure(false, "")?;
    route(&desk);
    let daemon = desk.f.start()?;
    desk.run(&format!("Check {ORDER} against {DEADLINE}."), false)?;
    crate::stop(daemon);
    let calls = desk.calls();
    let [root, plan, denied, report] = calls.as_slice() else {
        panic!("expected four requests, got {}", calls.len());
    };
    assert!(tool_names(root).contains(&LOOKUP));
    assert!(tool_names(root).contains(&"spawn_agent"));
    for worker in [plan, denied] {
        assert!(worker["messages"].to_string().contains(PLANNER));
        assert!(tool_names(worker).is_empty());
    }
    let error = last_receipt(denied).ok_or("missing rejected lookup")?;
    assert!(
        error.contains(LOOKUP) && error.contains("not advertised"),
        "{error}"
    );
    assert_no_dispatch_data(&calls, report);
    Ok(())
}

#[test]
#[ignore = "requires NUO_TEST_COLLABORATION_EXT"]
fn revoked_tool_cannot_run_after_the_planner_received_its_schema() -> Result<()> {
    let _serial = crate::support::serial();
    let desk = Desk::install()?;
    route(&desk);
    let daemon = desk.f.start()?;
    let pending = desk.f.mock.hold_request(PLANNER);
    std::thread::scope(|scope| -> Result<()> {
        let turn = scope.spawn(|| desk.run(&format!("Check {ORDER} against {DEADLINE}."), false));
        let held = pending.recv_timeout(Duration::from_secs(15))?;
        let calls = desk.calls();
        let plan = calls.last().ok_or("no planner request")?;
        assert!(plan["messages"].to_string().contains(PLANNER));
        assert_eq!(tool_names(plan), [LOOKUP]);
        plugin(&desk.f, &["revoke", "tool", &desk.reader])?;
        let reader = inventory(&desk.f)?
            .entries
            .into_iter()
            .find(|e| e.id == desk.reader)
            .ok_or("missing dispatch reader")?;
        assert_eq!(reader.admission, PluginAdmission::Revoked);
        held.send()?;
        turn.join().unwrap()?;
        Ok(())
    })?;
    crate::stop(daemon);
    let calls = desk.calls();
    let [_, _, denied, report] = calls.as_slice() else {
        panic!("expected four requests, got {}", calls.len());
    };
    let error = last_receipt(denied).ok_or("missing revoked lookup")?;
    assert!(error.contains("revoked"), "{error}");
    assert_no_dispatch_data(&calls, report);
    Ok(())
}

fn assert_no_dispatch_data(calls: &[Value], report: &Value) {
    assert!(last_receipt(report).is_some_and(|s| s.contains("Dispatch date unavailable")));
    for call in calls {
        let text = call["messages"].to_string();
        assert!(!text.contains(BIN) && !text.contains(DATE) && !text.contains(REVIEWER));
    }
}
