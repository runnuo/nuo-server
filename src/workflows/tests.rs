use super::runner::{WorkflowRunRequest, WorkflowRunner};
use super::*;
use futures::future::BoxFuture;
use nuo_plugin_host::app::Package;
use nuo_tool_sdk::{Tool, ToolContext, ToolOutput};
use serde_json::{Value, json};
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

struct StubExecutor {
    calls: Mutex<Vec<(String, String)>>,
    reply: Box<dyn Fn(&WorkflowTask) -> WorkflowTaskOutcome + Send + Sync>,
}

impl StubExecutor {
    fn new(reply: impl Fn(&WorkflowTask) -> WorkflowTaskOutcome + Send + Sync + 'static) -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            reply: Box::new(reply),
        }
    }
}

impl WorkflowExecutor for StubExecutor {
    fn authorize_revision<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async { Ok(()) })
    }

    fn execute<'a>(
        &'a self,
        task: WorkflowTask,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, WorkflowTaskOutcome> {
        Box::pin(async move {
            if cancel.is_cancelled() {
                return WorkflowTaskOutcome::cancelled("cancelled");
            }
            self.calls
                .lock()
                .await
                .push((task.role.clone(), task.prompt.clone()));
            (self.reply)(&task)
        })
    }
}

fn stage_native_bundle(id: &str, version: &str, strategy: &str, roles: &[&str]) -> String {
    let src = tempfile::tempdir().unwrap();
    let roles_toml = roles
        .iter()
        .map(|r| format!("\"{r}\""))
        .collect::<Vec<_>>()
        .join(", ");
    std::fs::write(
        src.path().join("plugin.toml"),
        format!(
            r#"
schema_version = 1
id = "{id}"
name = "Test {id}"
version = "{version}"
description = "Native {strategy} test workflow"
authors = ["Test"]

[orchestration]
abi = 2
state_version = 1
strategy = "{strategy}"
roles = [{roles_toml}]

[[actions]]
id = "status"
title = "Status"
operation = "status"
"#
        ),
    )
    .unwrap();
    let installed = nuo_plugin_host::app::command("install", src.path().to_str().unwrap()).unwrap();
    installed["sha256"].as_str().unwrap().to_owned()
}

fn leb_u32(mut v: u32, out: &mut Vec<u8>) {
    loop {
        let mut byte = (v & 0x7f) as u8;
        v >>= 7;
        if v != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if v == 0 {
            break;
        }
    }
}

fn leb_i64(mut v: i64, out: &mut Vec<u8>) {
    loop {
        let byte = (v & 0x7f) as u8;
        v >>= 7;
        let done = (v == 0 && (byte & 0x40) == 0) || (v == -1 && (byte & 0x40) != 0);
        out.push(if done { byte } else { byte | 0x80 });
        if done {
            break;
        }
    }
}

fn wasm_section(id: u8, body: &[u8], out: &mut Vec<u8>) {
    out.push(id);
    leb_u32(body.len() as u32, out);
    out.extend_from_slice(body);
}

fn build_constant_action_wasm(payload: &[u8]) -> Vec<u8> {
    let mut wasm = vec![0x00, b'a', b's', b'm', 0x01, 0x00, 0x00, 0x00];
    // Section 1: Type [(i32)->i32, ()->i64]
    wasm_section(1, &[2, 0x60, 1, 0x7f, 1, 0x7f, 0x60, 0, 1, 0x7e], &mut wasm);
    // Section 3: Function [type 0, type 1]
    wasm_section(3, &[2, 0, 1], &mut wasm);
    // Section 5: Memory [min 1 page]
    wasm_section(5, &[1, 0, 1], &mut wasm);
    // Section 7: Export ["memory", "nuo_input", "nuo_decide"]
    let mut exports = vec![3];
    for (name, kind, idx) in [
        ("memory", 0x02u8, 0u32),
        ("nuo_input", 0x00, 0),
        ("nuo_decide", 0x00, 1),
    ] {
        leb_u32(name.len() as u32, &mut exports);
        exports.extend_from_slice(name.as_bytes());
        exports.push(kind);
        leb_u32(idx, &mut exports);
    }
    wasm_section(7, &exports, &mut wasm);
    // Section 10: Code
    let mut f0 = vec![0, 0x41];
    leb_i64(4096, &mut f0);
    f0.push(0x0b);
    let packed = ((1024u64) << 32) | (payload.len() as u64);
    let mut f1 = vec![0, 0x42];
    leb_i64(packed as i64, &mut f1);
    f1.push(0x0b);
    let mut code = vec![2];
    for body in [&f0, &f1] {
        leb_u32(body.len() as u32, &mut code);
        code.extend_from_slice(body);
    }
    wasm_section(10, &code, &mut wasm);
    // Section 11: Data segment at offset 1024
    let mut data = vec![1, 0, 0x41];
    leb_i64(1024, &mut data);
    data.push(0x0b);
    leb_u32(payload.len() as u32, &mut data);
    data.extend_from_slice(payload);
    wasm_section(11, &data, &mut wasm);
    wasm
}

fn stage_wasm_bundle(id: &str, version: &str, roles: &[&str], action_json: &str) -> String {
    let wasm = build_constant_action_wasm(action_json.as_bytes());
    let src = tempfile::tempdir().unwrap();
    let roles_toml = roles
        .iter()
        .map(|r| format!("\"{r}\""))
        .collect::<Vec<_>>()
        .join(", ");
    std::fs::write(
        src.path().join("plugin.toml"),
        format!(
            r#"
schema_version = 1
id = "{id}"
name = "Wasm {id}"
version = "{version}"
description = "WASM test workflow"
authors = ["Test"]

[orchestration]
abi = 2
state_version = 1
roles = [{roles_toml}]

[[actions]]
id = "status"
title = "Status"
operation = "status"
"#
        ),
    )
    .unwrap();
    std::fs::write(src.path().join("app.wasm"), wasm).unwrap();
    let installed = nuo_plugin_host::app::command("install", src.path().to_str().unwrap()).unwrap();
    installed["sha256"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn runner_executes_native_pipeline_and_parallel_workflows() {
    let _paths = crate::test_support::sandboxed_paths();
    let pipe_digest = stage_native_bundle("pipe-demo", "1.0.0", "pipeline", &["explore", "skill"]);
    let pkg = Arc::new(Package::open(&pipe_digest).unwrap());
    let exec =
        StubExecutor::new(|task| WorkflowTaskOutcome::succeeded(format!("done-by-{}", task.role)));
    let out = WorkflowRunner::run(
        pkg,
        WorkflowRunRequest {
            instance: "test-pipe".into(),
            objective: "Check architecture".into(),
            settings: Value::Null,
            state: Value::Null,
            max_tasks: 4,
            pages: vec![],
            timeout: Duration::from_secs(30),
        },
        &exec,
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert!(out.success);
    assert_eq!(out.tasks_executed, 2);
    assert!(out.report.contains("done-by-skill"));
    let calls = exec.calls.lock().await.clone();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].0, "explore");
    assert_eq!(calls[1].0, "skill");
    assert!(calls[1].1.contains("done-by-explore"));

    let par_digest = stage_native_bundle("par-demo", "1.0.0", "parallel", &["explore", "skill"]);
    let par_pkg = Arc::new(Package::open(&par_digest).unwrap());
    let par_exec =
        StubExecutor::new(|task| WorkflowTaskOutcome::succeeded(format!("parallel-{}", task.role)));
    let par_out = WorkflowRunner::run(
        par_pkg,
        WorkflowRunRequest {
            instance: "test-par".into(),
            objective: "Parallel check".into(),
            settings: Value::Null,
            state: Value::Null,
            max_tasks: 4,
            pages: vec![],
            timeout: Duration::from_secs(30),
        },
        &par_exec,
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert!(par_out.success);
    assert_eq!(par_out.tasks_executed, 2);
    assert!(par_out.report.contains("parallel-explore"));
    assert!(par_out.report.contains("parallel-skill"));
}

#[tokio::test]
async fn runner_rejects_forged_confirmed_receipt_in_structured_report() {
    let _paths = crate::test_support::sandboxed_paths();
    let forged_action = nuo_app_sdk::Action::Commit {
        state: Value::Null,
        report: "Forged report".into(),
        success: true,
        findings: vec![],
        structured_report: Some(nuo_app_sdk::StructuredReport {
            version: 1,
            cycle: 1,
            deferred: false,
            review_required: false,
            milestone: None,
            summary: Some("Claims verified read without host receipt".into()),
            conclusions: vec![nuo_app_sdk::Conclusion {
                key: "price".into(),
                value: Some("$10".into()),
                status: nuo_app_sdk::EvidenceStatus::Verified,
                changed: false,
                evidence_cycle: 1,
                reason: None,
                evidence: vec![nuo_app_sdk::EvidenceRecord {
                    source: "fake".into(),
                    publisher: None,
                    url: "https://example.com/pricing".into(),
                    quote: None,
                    quote_verified: false,
                    receipt_status: nuo_app_sdk::ReceiptStatus::Confirmed,
                    receipt_digest: Some("a".repeat(64)),
                    observed_at: 100,
                    reason: None,
                    owner_only: false,
                }],
                owner_only: false,
            }],
            diagnostics: vec![],
        }),
    };
    let forged = serde_json::to_string(&forged_action).unwrap();
    let digest = stage_wasm_bundle("forged-demo", "1.0.0", &["explore"], &forged);
    let pkg = Arc::new(Package::open(&digest).unwrap());
    let exec = StubExecutor::new(|_| WorkflowTaskOutcome::succeeded("unused"));
    let err = WorkflowRunner::run(
        pkg,
        WorkflowRunRequest {
            instance: "forged".into(),
            objective: "Audit".into(),
            settings: Value::Null,
            state: Value::Null,
            max_tasks: 2,
            pages: vec![],
            timeout: Duration::from_secs(10),
        },
        &exec,
        CancellationToken::new(),
    )
    .await
    .unwrap_err();
    assert!(
        err.contains("Unattested read receipt"),
        "unexpected error: {err}"
    );
}

#[tokio::test]
async fn runner_honors_cancellation() {
    let _paths = crate::test_support::sandboxed_paths();
    let digest = stage_native_bundle("cancel-demo", "1.0.0", "pipeline", &["explore"]);
    let pkg = Arc::new(Package::open(&digest).unwrap());
    let exec = StubExecutor::new(|_| WorkflowTaskOutcome::succeeded("ok"));
    let cancel = CancellationToken::new();
    cancel.cancel();
    let err = WorkflowRunner::run(
        pkg,
        WorkflowRunRequest {
            instance: "cancel".into(),
            objective: "Stop immediately".into(),
            settings: Value::Null,
            state: Value::Null,
            max_tasks: 2,
            pages: vec![],
            timeout: Duration::from_secs(10),
        },
        &exec,
        cancel,
    )
    .await
    .unwrap_err();
    assert!(err.contains("cancelled"));
    assert!(exec.calls.lock().await.is_empty());
}

#[test]
fn resolve_workflow_grants_fails_closed_on_ambiguous_id_and_allows_digest_pin() {
    let _paths = crate::test_support::sandboxed_paths();
    let d1 = stage_native_bundle("dup-wf", "1.0.0", "pipeline", &["explore"]);
    let d2 = stage_native_bundle("dup-wf", "2.0.0", "parallel", &["explore"]);
    assert_ne!(d1, d2);

    // Logical ID matches two revisions -> fail closed (empty).
    let ambiguous = resolve_workflow_grants(&["dup-wf".to_string()]);
    assert!(ambiguous.is_empty());

    // Exact digest pin resolves unambiguously.
    let pinned =
        resolve_workflow_grants(&[d2.clone(), "../bad".to_string(), "missing".to_string()]);
    assert_eq!(pinned.len(), 1);
    assert_eq!(pinned[0].digest, d2);
    assert_eq!(pinned[0].version, "2.0.0");
}

#[tokio::test]
async fn run_workflow_tool_enforces_role_revalidation_and_returns_ui_view() {
    let _paths = crate::test_support::sandboxed_paths();
    let digest = stage_native_bundle("tool-demo", "1.0.0", "pipeline", &["explore"]);
    let grants = resolve_workflow_grants(&["tool-demo".to_string()]);
    assert_eq!(grants.len(), 1);

    let revalidated = Arc::new(AtomicUsize::new(0));
    let rev_counter = Arc::clone(&revalidated);
    let exec = Arc::new(StubExecutor::new(|task| {
        WorkflowTaskOutcome::succeeded(format!("checked: {}", task.prompt))
    }));
    let tool = RunWorkflowTool::new(
        grants.clone(),
        exec.clone(),
        Arc::new(move |role| {
            let counter = Arc::clone(&rev_counter);
            Box::pin(async move {
                counter.fetch_add(1, Ordering::SeqCst);
                if role == "explore" {
                    Ok(())
                } else {
                    Err("denied".into())
                }
            })
        }),
    );

    assert_eq!(tool.name(), "run_workflow");
    assert!(tool.spawns_subagent());
    assert!(tool.uses_child_admission());
    assert!(tool.is_available());

    // Unauthorized workflow ID refused cleanly.
    let refused = tool
        .execute_simple(json!({ "workflow": "unknown", "objective": "test" }))
        .await
        .unwrap();
    assert!(refused.is_error());
    assert!(refused.to_text().contains("not authorized"));

    // Authorized workflow succeeds and emits ToolOutput::View with bounded UiView.
    let output = tool
        .execute(
            &ToolContext::new("call-123"),
            json!({ "workflow": "tool-demo", "objective": "Inspect API boundaries" }),
        )
        .await
        .unwrap();
    assert_eq!(revalidated.load(Ordering::SeqCst), 1);
    match output {
        ToolOutput::View { text, view, failed } => {
            assert!(!failed);
            assert!(text.contains("tool-demo"));
            assert!(text.contains("Inspect API boundaries"));
            assert!(
                view.summary
                    .as_deref()
                    .unwrap_or_default()
                    .contains("tool-demo")
            );
        }
        other => panic!("expected ToolOutput::View, got {other:?}"),
    }

    // Missing role grant fails closed BEFORE dispatching any child.
    let denied_tool = RunWorkflowTool::new(
        grants,
        exec,
        Arc::new(|role| Box::pin(async move { Err(format!("role '{role}' not granted")) })),
    );
    let denied = denied_tool
        .execute_simple(json!({ "workflow": digest, "objective": "Inspect" }))
        .await
        .unwrap();
    assert!(denied.is_error());
    assert!(
        denied
            .to_text()
            .contains("not authorized or failed verification")
    );
}

#[tokio::test]
async fn run_workflow_rejects_invalid_limits_before_role_checks_or_dispatch() {
    let _paths = crate::test_support::sandboxed_paths();
    let digest = stage_native_bundle("limits", "1.0.0", "pipeline", &["explore"]);
    let exec = Arc::new(StubExecutor::new(|_| WorkflowTaskOutcome::succeeded("ok")));
    let checks = Arc::new(AtomicUsize::new(0));
    let counter = checks.clone();
    let tool = RunWorkflowTool::new(
        resolve_workflow_grants(&[digest]),
        exec.clone(),
        Arc::new(move |_| {
            counter.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok(()) })
        }),
    );
    let request = json!({"workflow":"limits", "objective":"Inspect"});
    let tasks = json!([null, false, "12", 12.5, -1, 0, 17, u64::MAX]);
    let timeout = json!([null, false, "12", 12.5, -1, 0, 9, 601, u64::MAX]);
    for (key, invalid) in [("max_tasks", tasks), ("timeout_secs", timeout)] {
        for value in invalid.as_array().unwrap() {
            let mut args = request.clone();
            args[key] = value.clone();
            let out = tool.execute_simple(args).await.unwrap();
            assert!(out.is_error(), "{key}={value}");
            assert!(out.to_text().contains(key), "{}", out.to_text());
        }
    }
    assert_eq!(checks.load(Ordering::SeqCst), 0);
    assert!(exec.calls.lock().await.is_empty());
    let default = tool.execute_simple(request.clone()).await.unwrap();
    assert!(!default.is_error());
    for (tasks, timeout) in [(1, 10), (16, 600)] {
        let mut args = request.clone();
        args["max_tasks"] = json!(tasks);
        args["timeout_secs"] = json!(timeout);
        assert!(!tool.execute_simple(args).await.unwrap().is_error());
    }
    assert_eq!(exec.calls.lock().await.len(), 3);
}

#[test]
fn abi3_validation_guards_tool_and_human_actions_and_blocks_abi2_downgrade() {
    let roles = vec!["explore".to_string()];
    let make_event = |abi: u32| nuo_app_sdk::Event {
        abi,
        instance: "test".into(),
        cycle: 1,
        started: 100,
        now: 100,
        interval_secs: None,
        objective: "Check".into(),
        settings: Value::Null,
        state: Value::Null,
        pages: vec![],
        remaining: 4,
        results: vec![],
        change: None,
    };

    let tool_action = nuo_app_sdk::Action::Tool {
        role: "explore".into(),
        tool: "find_files".into(),
        arguments: json!({"pattern": "*.rs"}),
    };
    assert!(validate_action(&tool_action, &roles, &make_event(2)).is_err());
    assert!(validate_action(&tool_action, &roles, &make_event(3)).is_ok());

    // Forbidden coordination / spawn / interactive tools are refused.
    for bad in [
        "spawn_agent",
        "ask_user",
        "run_workflow",
        "delegate_to_peer",
    ] {
        let forbidden = nuo_app_sdk::Action::Tool {
            role: "explore".into(),
            tool: bad.into(),
            arguments: json!({}),
        };
        assert!(
            validate_action(&forbidden, &roles, &make_event(3)).is_err(),
            "{bad} must be rejected"
        );
    }

    let human_action = nuo_app_sdk::Action::AwaitHuman {
        prompt: "Approve release?".into(),
        header: Some("Gate".into()),
        options: vec![
            nuo_app_sdk::HumanOption {
                label: "Approve".into(),
                description: Some("Ship it".into()),
            },
            nuo_app_sdk::HumanOption {
                label: "Hold".into(),
                description: None,
            },
        ],
    };
    assert!(validate_action(&human_action, &roles, &make_event(2)).is_err());
    assert!(validate_action(&human_action, &roles, &make_event(3)).is_ok());

    // Single option or duplicate option labels rejected.
    let single = nuo_app_sdk::Action::AwaitHuman {
        prompt: "Approve?".into(),
        header: None,
        options: vec![nuo_app_sdk::HumanOption {
            label: "Yes".into(),
            description: None,
        }],
    };
    assert!(validate_action(&single, &roles, &make_event(3)).is_err());
}

#[tokio::test]
async fn abi2_wasm_guest_is_rejected_if_it_emits_abi3_actions() {
    let _paths = crate::test_support::sandboxed_paths();
    let action = serde_json::to_string(&nuo_app_sdk::Action::Tool {
        role: "explore".into(),
        tool: "find_files".into(),
        arguments: json!({}),
    })
    .unwrap();
    let digest = stage_wasm_bundle("abi2-sneak", "1.0.0", &["explore"], &action);
    let pkg = Arc::new(Package::open(&digest).unwrap());
    let exec = StubExecutor::new(|_| WorkflowTaskOutcome::succeeded("unused"));
    let err = WorkflowRunner::run(
        pkg,
        WorkflowRunRequest {
            instance: "sneak".into(),
            objective: "Try ABI 3 from ABI 2".into(),
            settings: Value::Null,
            state: Value::Null,
            max_tasks: 2,
            pages: vec![],
            timeout: Duration::from_secs(10),
        },
        &exec,
        CancellationToken::new(),
    )
    .await
    .unwrap_err();
    assert!(err.contains("ABI 3"), "got: {err}");
}
