//! Full turn through the real binary: spawn a server, attach headless, stream
//! one provider round, persist the thread, and stop the instance.
//!
//! The only upstream is [`MockProvider`]; no test in this tier may reach a
//! live vendor.

use std::time::Duration;

use crate::support::{Cli, MockProvider, Sandbox};

#[test]
fn headless_turn_runs_against_a_hermetic_provider() -> crate::support::Result<()> {
    // Process-wide facts below:
    let _serial = crate::support::serial();
    let mock = MockProvider::with_response("pong")?;
    let sandbox = Sandbox::new()?;
    sandbox.configure_openai_mock("mock-provider", "mock", "mock-1", &mock.base_url())?;
    let bin = crate::support::binary_path()?;
    let _server = super::start(&sandbox, &bin)?;

    let output = Cli::new(&bin, &sandbox)
        .args(["--headless", "-p", "ping", "--json"])
        .timeout(Duration::from_secs(120))
        .output()?;
    assert!(
        output.status.success(),
        "headless run failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let stdout = String::from_utf8(output.stdout)?;
    let events: Vec<serde_json::Value> = stdout
        .lines()
        .filter(|line| !line.trim().is_empty())
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();

    let init = events
        .iter()
        .find(|event| event["type"] == "session_init")
        .ok_or("headless stream did not emit session_init")?;
    assert_eq!(init["provider"], "mock");
    assert_eq!(init["model"], "mock-1");
    assert!(
        events
            .iter()
            .any(|event| event["type"] == "text_delta" && event["delta"] == "pong"),
        "assistant delta was not streamed: {events:?}"
    );
    assert!(
        events
            .iter()
            .any(|event| event["type"] == "round_completed"),
        "round did not complete: {events:?}"
    );

    // The turn reached the configured endpoint with the exact model and the
    // resolved bearer credential. The title request is non-streaming; select
    // the streaming inference call.
    let requests = mock.wait_for_requests(1, Duration::from_secs(10))?;
    let main = requests
        .iter()
        .find(|request| request.body.contains("\"stream\":true"))
        .ok_or("mock provider never received the streaming inference request")?;
    assert!(main.path.ends_with("/v1/chat/completions"));
    assert!(main.body.contains("\"model\":\"mock-1\""));
    assert!(main.body.contains("ping"));
    assert_eq!(
        main.headers.get("authorization").map(String::as_str),
        Some("Bearer test-key"),
        "resolved credential did not reach the wire: {:?}",
        main.headers
    );

    // The session is durable and discoverable through the public CLI, not just
    // through the server's in-memory registry.
    let threads = Cli::new(&bin, &sandbox)
        .args(["thread", "ls", "--json"])
        .output()?;
    assert!(
        threads.status.success(),
        "thread ls failed: {}",
        String::from_utf8_lossy(&threads.stderr)
    );
    let rows: serde_json::Value = serde_json::from_slice(&threads.stdout)?;
    assert!(
        rows.as_array().is_some_and(|rows| !rows.is_empty()),
        "headless turn did not persist a discoverable thread: {rows:?}"
    );

    Ok(())
}

#[test]
fn headless_spawn_catalog_uses_the_granted_role_only() -> crate::support::Result<()> {
    let _serial = crate::support::serial();
    let mock = MockProvider::with_response("research complete")?;
    mock.first_tool_call(
        "spawn_agent",
        serde_json::json!({
            "description":"review evidence","role":"scout","prompt":"review test sample"
        }),
    );
    let sandbox = Sandbox::new()?;
    sandbox.configure_openai_mock("mock-provider", "mock", "mock-1", &mock.base_url())?;
    sandbox.write_file(
        &sandbox.config_dir().join("server.toml"),
        "[collaboration]\nspawn = ['scout']\n",
    )?;
    sandbox.write_file(
        &sandbox.config_dir().join("roles/scout/role.toml"),
        r#"
schema_version = 5
id = "scout"
name = "Test Scout"
version = "0.0.1"
instructions = "SCOUT_ONLY_INSTRUCTION"
workspace = "unbound"
[capabilities]
tools = ["read_url","spawn_agent"]
"#,
    )?;
    let bin = crate::support::binary_path()?;
    let _server = super::start(&sandbox, &bin)?;
    Cli::new(&bin, &sandbox)
        .args(["--headless", "-p", "start research", "--json"])
        .timeout(Duration::from_secs(90))
        .success()?;
    let requests: Vec<_> = mock
        .requests()
        .iter()
        .filter_map(|request| request.json())
        .filter(|body| body["stream"] == true)
        .collect();
    let Some([root, child, report]) = requests.first_chunk::<3>() else {
        return Err(format!("missing child execution: {requests:?}").into());
    };
    let spawn = root["tools"]
        .as_array()
        .and_then(|tools| {
            tools
                .iter()
                .find(|t| t["function"]["name"] == "spawn_agent")
        })
        .ok_or("missing spawn tool")?;
    assert_eq!(
        spawn["function"]["parameters"]["properties"]["role"]["enum"],
        serde_json::json!(["scout"])
    );
    assert!(
        child["messages"]
            .to_string()
            .contains("SCOUT_ONLY_INSTRUCTION")
    );
    assert!(!child["tools"].to_string().contains("spawn_agent"));
    assert!(
        !root["messages"]
            .to_string()
            .contains("SCOUT_ONLY_INSTRUCTION")
    );
    assert!(report["messages"].to_string().contains("research complete"));
    Ok(())
}

#[test]
fn empty_catalog_unmounts_spawn_from_developer() -> crate::support::Result<()> {
    let _serial = crate::support::serial();
    let mock = MockProvider::with_response("done")?;
    let sandbox = Sandbox::new()?;
    sandbox.configure_openai_mock("mock-provider", "mock", "mock-1", &mock.base_url())?;
    sandbox.write_file(
        &sandbox.config_dir().join("server.toml"),
        "[collaboration]\nspawn = []\n",
    )?;
    let bin = crate::support::binary_path()?;
    let _server = super::start(&sandbox, &bin)?;
    Cli::new(&bin, &sandbox)
        .args(["--headless", "-p", "check catalog", "--json"])
        .timeout(Duration::from_secs(90))
        .success()?;
    let root = mock
        .requests()
        .iter()
        .filter_map(|r| r.json())
        .find(|body| body["stream"] == true)
        .ok_or("missing inference request")?;
    for name in [
        "spawn_agent",
        "run_workflow",
        "list_peers",
        "delegate_to_peer",
        "publish_to_channel",
    ] {
        assert!(
            !root["tools"].to_string().contains(name),
            "{name} must be absent"
        );
    }
    Ok(())
}

#[test]
fn headless_run_workflow_executes_native_pipeline_and_prevents_recursion()
-> crate::support::Result<()> {
    let _serial = crate::support::serial();
    let mock = MockProvider::with_response("final parent summary")?;
    mock.set_stream_router(|body| {
        if body.contains("run workflow triage now") && !body.contains("Workflow `triage`") {
            return Some(MockProvider::tool_delta(
                "run_workflow",
                serde_json::json!({
                    "workflow": "triage",
                    "objective": "Verify timeout safety across handlers"
                }),
            ));
        }
        if body.contains("FIRST_STAGE_DONE") {
            return Some(serde_json::json!({
                "role": "assistant",
                "content": "SECOND_STAGE_DONE: confirmed safe"
            }));
        }
        if body.contains("Verify timeout safety across handlers")
            && !body.contains("run workflow triage now")
        {
            return Some(serde_json::json!({
                "role": "assistant",
                "content": "FIRST_STAGE_DONE: checked handlers"
            }));
        }
        None
    });

    let sandbox = Sandbox::new()?;
    sandbox.configure_openai_mock("mock-provider", "mock", "mock-1", &mock.base_url())?;
    let host = super::server_binary();

    // Stage a native pipeline workflow using built-in `explore` -> `skill`.
    let wf_src = sandbox.home().join("triage-wf");
    sandbox.write_file(
        &wf_src.join("plugin.toml"),
        r#"
schema_version = 1
id = "triage"
name = "Triage Pipeline"
version = "1.0.0"
description = "Two-stage native pipeline triage."
authors = ["Test"]

[orchestration]
abi = 2
state_version = 1
strategy = "pipeline"
roles = ["explore", "skill"]

[[actions]]
id = "report"
title = "Latest report"
operation = "report"
"#,
    )?;
    let install = sandbox
        .command(&host)
        .args(["app", "install", wf_src.to_str().unwrap()])
        .output()?;
    assert!(
        install.status.success(),
        "app install failed: {}",
        String::from_utf8_lossy(&install.stderr)
    );

    sandbox.write_file(
        &sandbox.config_dir().join("server.toml"),
        "[collaboration]\nspawn = [\"explore\", \"skill\"]\nworkflows = [\"triage\"]\n",
    )?;

    let bin = crate::support::binary_path()?;
    let _server = super::start(&sandbox, &bin)?;
    let out = Cli::new(&bin, &sandbox)
        .args(["--headless", "-p", "run workflow triage now", "--json"])
        .timeout(Duration::from_secs(90))
        .output()?;
    assert!(
        out.status.success(),
        "headless run_workflow failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    let requests: Vec<_> = mock
        .requests()
        .iter()
        .filter_map(|r| r.json())
        .filter(|body| body["stream"] == true)
        .collect();
    // Expect: 1 root call -> 2 pipeline child calls -> 1 final parent call.
    assert!(
        requests.len() >= 4,
        "expected >=4 streaming inference turns, got {}: {requests:?}",
        requests.len()
    );
    let root = &requests[0];
    assert!(
        root["tools"].to_string().contains("run_workflow"),
        "root turn must expose run_workflow"
    );
    let child_turns: Vec<_> = requests
        .iter()
        .skip(1)
        .filter(|r| {
            !r["messages"]
                .to_string()
                .contains("run workflow triage now")
        })
        .collect();
    assert_eq!(child_turns.len(), 2, "expected 2 pipeline child turns");
    for child in &child_turns {
        assert!(
            !child["tools"].to_string().contains("run_workflow"),
            "subagent must never receive run_workflow (no recursion)"
        );
        assert!(
            !child["tools"].to_string().contains("spawn_agent"),
            "subagent must never receive spawn_agent"
        );
    }
    let final_turn = requests.last().unwrap();
    let final_msgs = final_turn["messages"].to_string();
    assert!(
        final_msgs.contains("SECOND_STAGE_DONE"),
        "parent turn did not receive pipeline output: {final_msgs}"
    );
    Ok(())
}

#[test]
#[ignore = "requires NUO_TEST_REVIEW_APP pointing at the built ../nuo-ext-review checkout"]
fn headless_run_workflow_executes_review_wasm_with_attested_structured_report()
-> crate::support::Result<()> {
    let _serial = crate::support::serial();
    let review_dir = std::env::var("NUO_TEST_REVIEW_APP")
        .map_err(|_| "set NUO_TEST_REVIEW_APP to the built Review workflow directory")?;
    let mock = MockProvider::with_response("review complete")?;
    mock.set_stream_router(|body| {
        if body.contains("run interactive review") && !body.contains("Workflow `review`") {
            return Some(MockProvider::tool_delta(
                "run_workflow",
                serde_json::json!({
                    "workflow": "review",
                    "objective": "Change default timeout from 30s to 60s"
                }),
            ));
        }
        if body.contains("correctness") && !body.contains("run interactive review") {
            return Some(serde_json::json!({
                "role": "assistant",
                "content": serde_json::json!({
                    "approved": true,
                    "reason": "Timeout increase is bounded and safe."
                }).to_string()
            }));
        }
        if body.contains("test coverage") && !body.contains("run interactive review") {
            return Some(serde_json::json!({
                "role": "assistant",
                "content": serde_json::json!({
                    "approved": true,
                    "reason": "Unit and integration timeout tests cover the new default."
                }).to_string()
            }));
        }
        None
    });

    let sandbox = Sandbox::new()?;
    sandbox.configure_openai_mock("mock-provider", "mock", "mock-1", &mock.base_url())?;
    let host = super::server_binary();
    let install = sandbox
        .command(&host)
        .args(["app", "install", &review_dir])
        .output()?;
    assert!(
        install.status.success(),
        "review app install failed: {}",
        String::from_utf8_lossy(&install.stderr)
    );
    sandbox.write_file(
        &sandbox.config_dir().join("server.toml"),
        "[collaboration]\nspawn = [\"explore\"]\nworkflows = [\"review\"]\n",
    )?;

    let bin = crate::support::binary_path()?;
    let _server = super::start(&sandbox, &bin)?;
    let out = Cli::new(&bin, &sandbox)
        .args(["--headless", "-p", "run interactive review", "--json"])
        .timeout(Duration::from_secs(90))
        .output()?;
    assert!(
        out.status.success(),
        "interactive review workflow failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let requests: Vec<_> = mock
        .requests()
        .iter()
        .filter_map(|r| r.json())
        .filter(|body| body["stream"] == true)
        .collect();
    let final_msgs = requests.last().unwrap()["messages"].to_string();
    assert!(
        final_msgs.contains("Workflow `review` (succeeded") && final_msgs.contains("[reported]"),
        "parent did not receive attested structured Review report: {final_msgs}"
    );
    Ok(())
}

#[test]
#[ignore = "requires NUO_TEST_PREFLIGHT_EXT and NUO_TEST_FILESYSTEM_PACKAGE"]
fn headless_run_workflow_executes_abi3_preflight_tools_batch_and_fail_closed_gate()
-> crate::support::Result<()> {
    let _serial = crate::support::serial();
    let ext_dir = std::env::var("NUO_TEST_PREFLIGHT_EXT")
        .map_err(|_| "set NUO_TEST_PREFLIGHT_EXT to the ../nuo-ext-preflight checkout")?;
    let fs_pkg = std::env::var("NUO_TEST_FILESYSTEM_PACKAGE")
        .map_err(|_| "set NUO_TEST_FILESYSTEM_PACKAGE to built filesystem tool package dir")?;
    let mock = MockProvider::with_response("preflight finished")?;
    mock.set_stream_router(|body| {
        if body.contains("run abi3 preflight") && !body.contains("Workflow `preflight`") {
            return Some(MockProvider::tool_delta(
                "run_workflow",
                serde_json::json!({
                    "workflow": "preflight",
                    "objective": "Release v0.2.0 preflight check"
                }),
            ));
        }
        if body.contains("security hygiene") && !body.contains("run abi3 preflight") {
            // Prove deterministic Action::Tool (`find_files` + `search_text`) actually
            // scanned the real sandbox workspace before invoking the specialist LLM.
            assert!(
                body.contains("demo_auth.rs") && body.contains("TODO fix token check"),
                "specialist prompt missing deterministic Action::Tool scan results: {body}"
            );
            return Some(serde_json::json!({
                "role": "assistant",
                "content": serde_json::json!({
                    "passed": false,
                    "summary": "Unresolved auth TODO found in demo_auth.rs",
                    "blockers": ["demo_auth.rs has unresolved TODO fix token check"]
                }).to_string()
            }));
        }
        if body.contains("release readiness") && !body.contains("run abi3 preflight") {
            return Some(serde_json::json!({
                "role": "assistant",
                "content": serde_json::json!({
                    "passed": true,
                    "summary": "Docs and manifests look consistent.",
                    "blockers": []
                }).to_string()
            }));
        }
        None
    });

    let sandbox = Sandbox::new()?;
    sandbox.configure_openai_mock("mock-provider", "mock", "mock-1", &mock.base_url())?;
    // Seed a workspace file containing a TODO hit for Action::Tool (`find_files` + `search_text`).
    sandbox.write_file(
        &sandbox.workspace().join("src/demo_auth.rs"),
        "pub fn verify() {\n    // TODO fix token check\n}\n",
    )?;

    let host = super::server_binary();
    let bin = crate::support::binary_path()?;
    let server = super::start(&sandbox, &bin)?;

    let plugin = |args: &[&str]| -> crate::support::Result<Vec<u8>> {
        let out = sandbox.command(&host).arg("plugin").args(args).output()?;
        assert!(
            out.status.success(),
            "plugin {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        Ok(out.stdout)
    };
    plugin(&["install", &fs_pkg])?;
    plugin(&["approve", "tool", "filesystem"])?;
    let checked: serde_json::Value = serde_json::from_slice(&plugin(&["check", &ext_dir])?)?;
    let ext_digest = checked["digest"].as_str().unwrap().to_owned();
    plugin(&["install", &ext_dir])?;
    plugin(&["activate", &ext_digest, "agents", "auditor"])?;
    plugin(&["activate", &ext_digest, "workflows", "preflight"])?;

    let inv: nuo_protocol::PluginInventory = serde_json::from_slice(&plugin(&["list", "--json"])?)?;
    let auditor_id = inv
        .entries
        .iter()
        .find(|e| {
            e.origin
                .as_ref()
                .is_some_and(|o| o.revision == ext_digest && o.member == "auditor")
        })
        .map(|e| e.id.clone())
        .ok_or("activated auditor agent missing")?;
    plugin(&["approve", "agent", &auditor_id])?;

    // Verify plugin doctor passes on the activated ABI 3 extension graph.
    let doctor: serde_json::Value = serde_json::from_slice(&plugin(&["doctor", "--json"])?)?;
    assert_eq!(doctor["ok"], true, "doctor failed: {doctor}");

    sandbox.write_file(
        &sandbox.config_dir().join("server.toml"),
        format!("[collaboration]\nspawn = [\"{auditor_id}\"]\nworkflows = [\"preflight\"]\n"),
    )?;
    // Restart server cleanly so initial config loads both grants immediately.
    super::stop(server);
    let _server = super::start(&sandbox, &bin)?;

    let out = Cli::new(&bin, &sandbox)
        .args(["--headless", "-p", "run abi3 preflight", "--json"])
        .timeout(Duration::from_secs(90))
        .output()?;
    assert!(
        out.status.success(),
        "abi3 preflight run failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let requests: Vec<_> = mock
        .requests()
        .iter()
        .filter_map(|r| r.json())
        .filter(|body| body["stream"] == true)
        .collect();
    let final_msgs = requests.last().unwrap()["messages"].to_string();
    // Blocker triggers Action::AwaitHuman -> headless Autonomous mode fails closed cleanly!
    assert!(
        final_msgs.contains("Workflow `preflight` (failed")
            && final_msgs.contains("unattended / no operator approval")
            && final_msgs.contains("[conflict]"),
        "expected fail-closed ABI 3 gate verdict, got: {final_msgs}"
    );
    Ok(())
}

#[tokio::test]
async fn room_slash_commands_floor_control_mention_routing_and_reload() -> crate::support::Result<()>
{
    use crate::support::ws::{connect_ws, next_json};
    use futures::SinkExt;
    use tokio_tungstenite::tungstenite::Message as WsMsg;

    let _serial = crate::support::serial();
    let mock = MockProvider::with_response("fallback")?;
    mock.set_stream_router(|body| {
        if body.contains("(`@developer`)") {
            return Some(serde_json::json!({
                "role": "assistant",
                "content": "Developer: bounded LRU with TTL."
            }));
        }
        if body.contains("(`@reviewer`)") {
            return Some(serde_json::json!({
                "role": "assistant",
                "content": "Reviewer: watch thundering herd on TTL expiry."
            }));
        }
        None
    });

    let sandbox = Sandbox::new()?;
    sandbox.configure_openai_mock("mock-provider", "mock", "mock-1", &mock.base_url())?;
    sandbox.write_file(
        &sandbox.config_dir().join("roles/reviewer/agent.toml"),
        "schema_version = 5\n\
         id = \"reviewer\"\n\
         name = \"Code Reviewer\"\n\
         version = \"0.1.0\"\n\
         description = \"Reviews architecture and edge cases\"\n\
         workspace = \"bound\"\n\
         instructions = \"Focus on failure modes and invariants.\"\n\
         \n\
         [capabilities]\n\
         tools = [\"read\"]\n\
         \n\
         [permissions]\n\
         confined = true\n",
    )?;

    let bin = crate::support::binary_path()?;
    let server = super::start(&sandbox, &bin)?;

    let mut ws = connect_ws(&sandbox).await?;
    ws.send(WsMsg::Text(
        serde_json::json!({
            "type": "Control",
            "request_id": 1,
            "request": {
                "verb": "create_thread",
                "project": sandbox.workspace().to_string_lossy()
            }
        })
        .to_string()
        .into(),
    ))
    .await?;

    let thread_id = loop {
        let v = next_json(&mut ws).await?;
        if v["type"] == "ControlReply" && v["request_id"] == 1 {
            assert_eq!(v["ok"], true, "create_thread failed: {v}");
            break v["thread_id"].as_str().unwrap().to_string();
        }
    };

    ws.send(WsMsg::Text(
        serde_json::json!({
            "type": "Subscribe",
            "request_id": 2,
            "target": { "kind": "attach", "id": thread_id }
        })
        .to_string()
        .into(),
    ))
    .await?;

    loop {
        let v = next_json(&mut ws).await?;
        if v["type"] == "Response" && v["response"]["ThreadPhase"]["phase"]["phase"] == "ready" {
            break;
        }
    }

    // 1. Create a 2-agent room via `/room create`.
    ws.send(WsMsg::Text(
        serde_json::json!({
            "type": "Request",
            "thread_id": thread_id,
            "request": {
                "SlashCommand": "/room create developer reviewer --name \"Design Panel\""
            }
        })
        .to_string()
        .into(),
    ))
    .await?;

    let mut saw_room_harness = false;
    let mut saw_room_ack = false;
    while !(saw_room_harness && saw_room_ack) {
        let v = next_json(&mut ws).await?;
        if let Some(ev) = v
            .pointer("/response/Round/scope/Session/event")
            .or_else(|| v.pointer("/response/Round/scope/Turn/event"))
        {
            if let Some(harness) = ev.get("HarnessState")
                && harness["room"]["name"] == "Design Panel"
            {
                assert_eq!(harness["room"]["members"].as_array().unwrap().len(), 2);
                saw_room_harness = true;
            }
            if let Some(cmd) = ev.get("CommandResult")
                && cmd["name"] == "room"
            {
                let ack = cmd["result"].to_string();
                assert!(
                    ack.contains("Design Panel (2)"),
                    "expected Design Panel ack, got: {ack}"
                );
                saw_room_ack = true;
            }
        }
    }

    // 2. Round 1 (no @mention): both Developer and Code Reviewer speak in order.
    ws.send(WsMsg::Text(
        serde_json::json!({
            "type": "Request",
            "thread_id": thread_id,
            "request": {
                "Prompt": { "text": "Review the cache design", "images": [], "sent_at_ms": null }
            }
        })
        .to_string()
        .into(),
    ))
    .await?;

    let mut speakers_r1 = Vec::new();
    let mut completed_r1 = 0usize;
    loop {
        let v = next_json(&mut ws).await?;
        if let Some(ev) = v
            .pointer("/response/Round/scope/Session/event")
            .or_else(|| v.pointer("/response/Round/scope/Turn/event"))
        {
            if let Some(sp) = ev.get("SpeakerStarted") {
                speakers_r1.push((
                    sp["agent_id"].as_str().unwrap().to_string(),
                    sp["agent_name"].as_str().unwrap().to_string(),
                ));
            }
            if ev.get("RoundCompleted").is_some() {
                completed_r1 += 1;
            }
            if let Some(harness) = ev.get("HarnessState")
                && harness["loop_status"] == "idle"
                && completed_r1 > 0
            {
                break;
            }
        }
    }
    assert_eq!(
        speakers_r1,
        vec![
            ("developer".to_string(), "Developer".to_string()),
            ("reviewer".to_string(), "Code Reviewer".to_string()),
        ]
    );
    assert_eq!(completed_r1, 1);

    // Verify Code Reviewer received Developer's turn framed with `[Developer]:`.
    let stream_reqs: Vec<serde_json::Value> = mock
        .requests()
        .iter()
        .filter_map(|r| r.json())
        .filter(|b| b["stream"] == true)
        .collect();
    assert!(stream_reqs.len() >= 2);
    let reviewer_req = stream_reqs
        .iter()
        .find(|b| b.to_string().contains("(`@reviewer`)"))
        .ok_or("missing Code Reviewer model request")?;
    assert!(
        reviewer_req["messages"]
            .to_string()
            .contains("[Developer]: Developer: bounded LRU with TTL."),
        "Code Reviewer did not see Developer's framed reply: {reviewer_req}"
    );

    // 3. Round 2 (@reviewer mention): ONLY Code Reviewer responds.
    ws.send(WsMsg::Text(
        serde_json::json!({
            "type": "Request",
            "thread_id": thread_id,
            "request": {
                "Prompt": { "text": "@reviewer Check eviction edge cases only", "images": [], "sent_at_ms": null }
            }
        })
        .to_string()
        .into(),
    ))
    .await?;

    let mut speakers_r2 = Vec::new();
    let mut completed_r2 = 0usize;
    loop {
        let v = next_json(&mut ws).await?;
        if let Some(ev) = v
            .pointer("/response/Round/scope/Session/event")
            .or_else(|| v.pointer("/response/Round/scope/Turn/event"))
        {
            if let Some(sp) = ev.get("SpeakerStarted") {
                speakers_r2.push(sp["agent_id"].as_str().unwrap().to_string());
            }
            if ev.get("RoundCompleted").is_some() {
                completed_r2 += 1;
            }
            if let Some(harness) = ev.get("HarnessState")
                && harness["loop_status"] == "idle"
                && completed_r2 > 0
            {
                break;
            }
        }
    }
    assert_eq!(speakers_r2, vec!["reviewer".to_string()]);
    assert_eq!(completed_r2, 1);

    drop(ws);

    // 4. Restart the server and verify durable SQLite Room + speaker attribution survive reload.
    super::stop(server);
    let _restarted = super::start(&sandbox, &bin)?;
    let mut ws2 = connect_ws(&sandbox).await?;
    ws2.send(WsMsg::Text(
        serde_json::json!({
            "type": "Subscribe",
            "request_id": 10,
            "target": { "kind": "attach", "id": thread_id }
        })
        .to_string()
        .into(),
    ))
    .await?;

    let snapshot = loop {
        let v = next_json(&mut ws2).await?;
        if let Some(snap) = v.pointer("/response/ThreadSnapshot") {
            break snap.clone();
        }
    };
    assert_eq!(snapshot["harness_state"]["room"]["name"], "Design Panel");
    let msgs = snapshot["messages"].as_array().unwrap();
    let visible: Vec<&serde_json::Value> = msgs.iter().filter(|m| m["hidden"] != true).collect();
    assert_eq!(
        visible.len(),
        5,
        "expected 2 user + 3 attributed assistant messages, got: {visible:?}"
    );
    assert_eq!(visible[1]["speaker_id"], "developer");
    assert_eq!(visible[1]["speaker_name"], "Developer");
    assert_eq!(visible[2]["speaker_id"], "reviewer");
    assert_eq!(visible[2]["speaker_name"], "Code Reviewer");
    assert_eq!(visible[4]["speaker_id"], "reviewer");
    assert_eq!(visible[4]["speaker_name"], "Code Reviewer");
    Ok(())
}
