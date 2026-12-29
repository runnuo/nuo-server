use super::*;

#[test]
#[ignore = "requires NUO_TEST_REVIEW_APP"]
fn owner_edits_are_reviewed_and_archive_keeps_usage() -> Result<()> {
    let _serial = crate::support::serial();
    let sandbox = Sandbox::new()?;
    let mock = MockProvider::with_response(ANSWER)?;
    let bin = binary_path()?;
    let session = seed_parent(&sandbox, &mock, &bin)?;
    let install = Cli::new(&server_binary(), &sandbox)
        .args(["app", "install", &std::env::var("NUO_TEST_REVIEW_APP")?])
        .success()?;
    let pkg: Value = serde_json::from_slice(&install.stdout)?;
    let sha = pkg["sha256"].as_str().unwrap();
    let file = sandbox.config_dir().join("server.toml");
    let original = format!(
        r#"# retained
[collaboration]
spawn=["explore"]

[[schedules]]
id="audit"
session="{session}"
agent="explore"
prompt="original"
on_event="manual-audit"
max_runs=1
[schedules.app]
id="review"
sha256="{sha}"
state_version=1
max_tasks=2

[[schedules]]
id="clock"
session="{session}"
agent="explore"
prompt="timer"
enabled=false
on_event="manual-clock"
max_runs=1
[schedules.app]
id="review"
sha256="{sha}"
state_version=1
max_tasks=2
"#
    );
    sandbox.write_file(&file, &original)?;
    let daemon = start(&sandbox, &bin)?;
    let before = super::super::streamed(&mock).len();
    let command = |args: &[&str]| {
        Cli::new(&bin, &sandbox)
            .args(["action", "--manage"])
            .args(args.iter().copied())
            .arg("--json")
    };
    let call = |args: &[&str]| -> Result<Value> {
        Ok(serde_json::from_slice(&command(args).success()?.stdout)?)
    };
    let apply = |args: &[&str]| -> Result<Value> {
        let review = call(args)?;
        let token = review["confirm"].as_str().unwrap();
        let reply: Value =
            serde_json::from_slice(&command(args).args(["--apply", token]).success()?.stdout)?;
        assert_eq!(reply["applied"], true);
        Ok(reply)
    };
    assert!(
        !command(&["audit", "edit", "--set", "plan.prompt=x"])
            .output()?
            .status
            .success()
    );
    assert!(!command(&["audit", "archive"]).output()?.status.success());
    let pause = call(&["audit", "pause"])?;
    assert_eq!(std::fs::read_to_string(&file)?, original);
    sandbox.write_file(&file, format!("{original}# changed\n"))?;
    assert!(
        !command(&[
            "audit",
            "pause",
            "--apply",
            pause["confirm"].as_str().unwrap()
        ])
        .output()?
        .status
        .success()
    );
    apply(&["audit", "pause"])?;
    assert_eq!(call(&["audit"])?["runtime"]["state"], "paused");
    apply(&["audit", "edit", "--set", "plan.prompt=review carefully"])?;
    let saved = std::fs::read_to_string(&file)?;
    assert!(
        saved.contains("# retained")
            && saved.contains("# changed")
            && saved.contains("review carefully"),
        "{saved}"
    );
    assert!(
        !command(&["clock", "edit", "--set", "plan.every_secs=600"])
            .output()?
            .status
            .success()
    );
    apply(&[
        "clock",
        "edit",
        "--set",
        "plan.every_secs=600",
        "--set",
        "plan.max_cost_nano_usd=1000000",
    ])?;
    let clock = call(&["clock", "resume"])?;
    assert!(clock["notices"].to_string().contains("600 seconds"));
    assert_eq!(call(&["clock"])?["runtime"]["state"], "paused");
    apply(&["audit", "resume"])?;
    assert_eq!(super::super::streamed(&mock).len(), before);
    mock.queue_json_replies([
        json!({"approved":true,"reason":"ok"}),
        json!({"approved":true,"reason":"ok"}),
    ]);
    Cli::new(&bin, &sandbox)
        .args(["action", "audit", "run", "e1"])
        .success()?;
    wait_success(&sandbox, "audit", "finished", 1)?;
    apply(&["audit", "pause"])?;
    let paused = call(&["audit"])?;
    assert_eq!(paused["runtime"]["usage"]["requests"], 2);
    assert!(
        !command(&[
            "audit",
            "edit",
            "--set",
            "plan.every_secs=300",
            "--set",
            "plan.max_cost_nano_usd=999"
        ])
        .output()?
        .status
        .success()
    );
    apply(&["audit", "archive"])?;
    let archived = call(&["audit"])?;
    assert_eq!(archived["runtime"]["state"], "archived");
    assert_eq!(archived["history"], paused["history"]);
    assert_eq!(archived["runtime"]["usage"], paused["runtime"]["usage"]);
    assert_eq!(call(&["clock"])?["runtime"]["state"], "paused");
    assert!(archived["history"][0]["report"].is_string());
    assert_eq!(
        archived["history"][0]["structured"]["review_required"],
        json!(false)
    );
    assert_eq!(
        archived["history"][0]["structured"]["conclusions"][0]["status"],
        json!("reported")
    );
    mock.queue_json_replies([
        json!({"approved":true,"reason":"ok"}),
        json!({"approved":true,"reason":"ok"}),
    ]);
    apply(&["clock", "resume"])?;
    // A capped route may stop after the first unpriced request. It must never exceed one cycle.
    let timed = super::super::wait_for(&sandbox, "clock", |r| r["state"] == "finished")?;
    assert_eq!(timed["attempts"], 1);
    assert!(
        timed["last_outcome"] == "succeeded" || timed["app"]["incomplete"] == true,
        "{timed}"
    );
    stop(daemon);
    Ok(())
}

#[test]
#[ignore = "requires NUO_TEST_SCOUT_APP"]
fn scout_structured_report_traces_evidence_and_distinguishes_mirror_and_truncation() -> Result<()> {
    let _serial = crate::support::serial();
    let sandbox = Sandbox::new()?;
    let mock = MockProvider::with_response(ANSWER)?;
    let bin = binary_path()?;
    let server = server_binary();
    let session = seed_parent(&sandbox, &mock, &bin)?;

    let url_one = "https://one.example/release";
    let url_two = "https://two.example/index";
    let url_long = "https://one.example/long";
    let version_file = sandbox.home().join("version.txt");
    sandbox.write_file(&version_file, "1.85.0")?;
    let web_dir = super::super::reader::stage(&sandbox, &version_file, url_one, url_two, url_long)?;

    let daemon = start(&sandbox, &bin)?;
    let plugin = |args: &[&str]| -> Result<Vec<u8>> {
        Ok(Cli::new(&server, &sandbox)
            .arg("plugin")
            .args(args.iter().copied())
            .success()?
            .stdout)
    };
    plugin(&["install", web_dir.to_str().unwrap()])?;
    plugin(&["approve", "tool", "web"])?;
    let scout_src = std::env::var("NUO_TEST_SCOUT_APP")?;
    let checked: Value = serde_json::from_slice(&plugin(&["check", &scout_src])?)?;
    let scout_digest = checked["digest"].as_str().unwrap();
    plugin(&["install", &scout_src])?;
    for (group, name) in [
        ("agents", "scout"),
        ("agents", "reviewer"),
        ("workflows", "scout"),
    ] {
        plugin(&["activate", scout_digest, group, name])?;
    }
    let inventory: nuo_protocol::PluginInventory =
        serde_json::from_slice(&plugin(&["list", "--json"])?)?;
    let wf = &inventory.bundles[0];

    // Setup three plans: independent publishers, same-publisher mirror, and truncated read.
    let setup_plan = |id: &str, u1: &str, p1: &str, u2: &str, p2: &str| -> Result<()> {
        let base_args = [
            "action",
            "--setup",
            &wf.digest,
            id,
            &session,
            "--prompt",
            "Verify the Rust release version under key version.",
            "--set",
            &format!("sources.1.url={u1}"),
            "--set",
            &format!("sources.1.publisher={p1}"),
            "--set",
            &format!("sources.2.url={u2}"),
            "--set",
            &format!("sources.2.publisher={p2}"),
            "--set",
            "plan.max_runs=2",
            "--set",
            "plan.max_tasks=3",
            "--set",
            "plan.cooldown_secs=1",
            "--json",
        ];
        let preview: Value =
            serde_json::from_slice(&Cli::new(&bin, &sandbox).args(base_args).success()?.stdout)?;
        let token = preview["confirm"].as_str().expect("setup ready");
        Cli::new(&bin, &sandbox)
            .args(base_args)
            .args(["--apply", token])
            .success()?;
        Ok(())
    };
    setup_plan("verified", url_one, "one", url_two, "two")?;
    setup_plan("mirror", url_one, "same", url_two, "same")?;
    setup_plan("truncated", url_long, "one", url_two, "two")?;

    // Deterministic router for concurrent survey children + reviewer.
    let router_version_file = version_file.clone();
    mock.set_stream_router(move |body| {
        let Ok(req) = serde_json::from_str::<Value>(body) else {
            return None;
        };
        let msgs = req["messages"].as_array()?;
        let has_tool_result = msgs.iter().any(|m| m["role"] == "tool");
        let full = req["messages"].to_string();
        let ver = std::fs::read_to_string(&router_version_file).unwrap_or_else(|_| "1.85.0".into());
        let ver = ver.trim();
        if full.contains("Summarize only the accepted observations") {
            return Some(json!({
                "role": "assistant",
                "content": format!("Two independent publishers confirmed {ver}.")
            }));
        }
        for url in [url_one, url_two, url_long] {
            if full.contains(url) {
                if !has_tool_result {
                    return Some(MockProvider::tool_delta("read_url", json!({"url": url})));
                }
                return Some(json!({
                    "role": "assistant",
                    "content": json!({"key":"version","summary":ver,"url":url}).to_string()
                }));
            }
        }
        None
    });

    // 1. Two independent publishers agree -> Verified with full provenance in Report and Manage.
    Cli::new(&bin, &sandbox)
        .args(["action", "verified", "run", "r1"])
        .success()?;
    wait_success(&sandbox, "verified", "watching", 1)?;

    let report_json: nuo_protocol::plugin::bundle::UiView = serde_json::from_slice(
        &Cli::new(&bin, &sandbox)
            .args(["action", "verified", "report", "--json"])
            .success()?
            .stdout,
    )?;
    assert!(report_json.is_valid());
    assert!(!report_json.failed);
    assert_eq!(serde_json::to_value(&report_json.root)?["type"], "stack");
    for expected in [
        "Cycle 1 · verified",
        "[verified] version = 1.85.0 (cycle 1) · changed",
        "(one)",
        "(two)",
        "\"1.85.0\" [quote verified]",
        "receipt confirmed",
        "observed ",
        url_one,
        url_two,
    ] {
        assert!(
            report_json.fallback.contains(expected),
            "missing {expected} in report fallback:\n{}",
            report_json.fallback
        );
    }
    let report_plain = String::from_utf8(
        Cli::new(&bin, &sandbox)
            .args(["action", "verified", "report"])
            .success()?
            .stdout,
    )?;
    assert_eq!(report_plain.trim_end(), report_json.fallback.trim_end());

    let manage_json: nuo_protocol::plugin::management::ChangeReview = serde_json::from_slice(
        &Cli::new(&bin, &sandbox)
            .args(["action", "--manage", "verified", "--json"])
            .success()?
            .stdout,
    )?;
    let sr = manage_json.history[0]
        .structured
        .as_ref()
        .expect("structured report in manage history");
    assert_eq!(sr.cycle, 1);
    assert_eq!(sr.conclusions.len(), 1);
    assert_eq!(
        sr.conclusions[0].status,
        nuo_protocol::plugin::report::EvidenceStatus::Verified
    );
    assert_eq!(sr.conclusions[0].evidence.len(), 2);
    assert!(sr.conclusions[0].evidence.iter().all(|e| e.observed_at > 0));
    let manage_plain = String::from_utf8(
        Cli::new(&bin, &sandbox)
            .args(["action", "--manage", "verified"])
            .success()?
            .stdout,
    )?;
    assert!(manage_plain.contains("[verified] version = 1.85.0 (cycle 1)"));

    // 2. Same publisher / mirror -> Unverified (single_publisher) with both sources visible.
    Cli::new(&bin, &sandbox)
        .args(["action", "mirror", "run", "m1"])
        .success()?;
    super::super::wait_for(&sandbox, "mirror", |r| {
        r["attempts"] == 1 && r["active"].is_null()
    })?;
    let mirror_manage: nuo_protocol::plugin::management::ChangeReview = serde_json::from_slice(
        &Cli::new(&bin, &sandbox)
            .args(["action", "--manage", "mirror", "--json"])
            .success()?
            .stdout,
    )?;
    let msr = mirror_manage.history[0]
        .structured
        .as_ref()
        .expect("mirror structured report");
    assert!(msr.review_required);
    assert_eq!(
        msr.conclusions[0].status,
        nuo_protocol::plugin::report::EvidenceStatus::Unverified
    );
    assert_eq!(
        msr.conclusions[0].reason.as_deref(),
        Some("single_publisher")
    );
    assert_eq!(msr.conclusions[0].evidence.len(), 2);

    // 3. Truncated read -> Truncated status + receipt_status=truncated (not missing_read_receipt).
    Cli::new(&bin, &sandbox)
        .args(["action", "truncated", "run", "t1"])
        .success()?;
    super::super::wait_for(&sandbox, "truncated", |r| {
        r["attempts"] == 1 && r["active"].is_null()
    })?;
    let trunc_report: nuo_protocol::plugin::bundle::UiView = serde_json::from_slice(
        &Cli::new(&bin, &sandbox)
            .args(["action", "truncated", "report", "--json"])
            .success()?
            .stdout,
    )?;
    assert!(trunc_report.failed);
    assert!(
        trunc_report.fallback.contains("[truncated]")
            && trunc_report.fallback.contains("receipt truncated"),
        "expected truncated classification in:\n{}",
        trunc_report.fallback
    );
    let trunc_manage: nuo_protocol::plugin::management::ChangeReview = serde_json::from_slice(
        &Cli::new(&bin, &sandbox)
            .args(["action", "--manage", "truncated", "--json"])
            .success()?
            .stdout,
    )?;
    let tsr = trunc_manage.history[0]
        .structured
        .as_ref()
        .expect("truncated structured report");
    assert_eq!(
        tsr.conclusions[0].status,
        nuo_protocol::plugin::report::EvidenceStatus::Truncated
    );
    assert!(tsr.diagnostics.iter().any(|d| {
        d.status == nuo_protocol::plugin::report::EvidenceStatus::Truncated
            && d.reason == "truncated"
            && d.receipt_status == Some(nuo_protocol::plugin::report::ReceiptStatus::Truncated)
    }));

    // 4. Multi-cycle live diff (1.85.0 -> 1.86.0), filtered history search, and safe export via CLI.
    sandbox.write_file(&version_file, "1.86.0")?;
    std::thread::sleep(std::time::Duration::from_millis(1200));
    Cli::new(&bin, &sandbox)
        .args(["action", "verified", "run", "r2"])
        .success()?;
    wait_success(&sandbox, "verified", "finished", 2)?;

    let manage2: nuo_protocol::plugin::management::ChangeReview = serde_json::from_slice(
        &Cli::new(&bin, &sandbox)
            .args(["action", "--manage", "verified", "--json"])
            .success()?
            .stdout,
    )?;
    let latest_diff = manage2
        .latest_diff
        .expect("automatic latest_diff in manage");
    assert_eq!(latest_diff.from_cycle, 1);
    assert_eq!(latest_diff.to_cycle, 2);
    assert_eq!(
        latest_diff.entries[0].kind,
        nuo_protocol::plugin::report::DiffKind::Changed
    );
    assert_eq!(
        latest_diff.entries[0].before_value.as_deref(),
        Some("1.85.0")
    );
    assert_eq!(
        latest_diff.entries[0].after_value.as_deref(),
        Some("1.86.0")
    );
    assert_eq!(manage2.retention.as_ref().unwrap().hot_count, 2);

    let diff_plain = String::from_utf8(
        Cli::new(&bin, &sandbox)
            .args(["action", "--diff", "verified", "1", "2"])
            .success()?
            .stdout,
    )?;
    assert!(
        diff_plain.contains("1.85.0 -> 1.86.0"),
        "missing diff change in:\n{diff_plain}"
    );

    let search_out: nuo_protocol::plugin::history::HistoryResponse = serde_json::from_slice(
        &Cli::new(&bin, &sandbox)
            .args([
                "action",
                "--history",
                "verified",
                "--key",
                "version",
                "--status",
                "verified",
                "--json",
            ])
            .success()?
            .stdout,
    )?;
    assert_eq!(search_out.runs.len(), 2);
    assert_eq!(search_out.retention.hot_count, 2);
    assert_eq!(search_out.retention.archived_count, 0);

    let export_path = sandbox.home().join("verified-export.md");
    Cli::new(&bin, &sandbox)
        .args([
            "action",
            "--export",
            "verified",
            "--format",
            "markdown",
            "--from",
            "1",
            "--to",
            "2",
            "--out",
            export_path.to_str().unwrap(),
        ])
        .success()?;
    let exported_md = std::fs::read_to_string(&export_path)?;
    assert!(
        exported_md.contains("1.85.0")
            && exported_md.contains("1.86.0")
            && exported_md.contains("1.85.0 -> 1.86.0")
            && exported_md.contains(url_one),
        "{exported_md}"
    );
    assert!(!exported_md.contains(&session));
    assert!(!exported_md.contains("cost_nano_usd"));

    let exported_json: Value = serde_json::from_slice(
        &Cli::new(&bin, &sandbox)
            .args([
                "action",
                "--export",
                "verified",
                "--format",
                "json",
                "--from",
                "1",
                "--to",
                "2",
                "--verified-only",
            ])
            .success()?
            .stdout,
    )?;
    assert_eq!(exported_json["format"], "nuo.workflow.export/1");
    assert_eq!(exported_json["cycles"], json!([1, 2]));
    assert_eq!(exported_json["truncated"], json!(false));
    assert!(
        exported_json["redacted"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "unverified_entries")
    );
    assert!(!exported_json.to_string().contains(&session));

    // Verified-only export on a plan with no verified conclusions fails explicitly.
    assert!(
        !Cli::new(&bin, &sandbox)
            .args([
                "action",
                "--export",
                "truncated",
                "--format",
                "json",
                "--verified-only",
            ])
            .output()?
            .status
            .success()
    );

    // Remote flags must be rejected for --history, --diff, and --export.
    for flag in ["--history", "--diff", "--export"] {
        assert!(
            !Cli::new(&bin, &sandbox)
                .args(["action", "--remote", "ws://127.0.0.1:1", flag, "verified"])
                .output()?
                .status
                .success()
        );
    }

    stop(daemon);
    Ok(())
}

#[test]
#[ignore = "requires NUO_TEST_SCOUT_APP"]
fn scout_proactive_discovery_online_review_promotion_and_spend_suppression() -> Result<()> {
    let _serial = crate::support::serial();
    let sandbox = Sandbox::new()?;
    let mock = MockProvider::with_response(ANSWER)?;
    let bin = binary_path()?;
    let server = server_binary();
    let session = seed_parent(&sandbox, &mock, &bin)?;

    let url_one = "https://one.example/release";
    let url_two = "https://two.example/index";
    let url_candidate = "https://three.example/release";
    let url_spam = "https://spam.example/bad";

    // Hermetic stdio `web` fixture providing BOTH search_web and read_url without network.
    let web_dir = sandbox.workspace().join("web");
    sandbox.write_file(
        &web_dir.join("tool.toml"),
        r#"schema_version = 1
id = "web"
name = "Hermetic Web Search & Read Fixture"
version = "0.0.1"
description = "Offline search_web and read_url fixture for proactive discovery acceptance."
runtime = "stdio"
command = ["bin/nuo-tool-web"]

[permissions]
confined = true
network = false
config = false

[provides]
tools = ["read_url", "search_web"]
"#,
    )?;
    let script = format!(
        r##"#!/usr/bin/env python3
import json, sys

DESCRIPTORS = [
    {{
        "name": "read_url",
        "aliases": [],
        "description": "Offline read_url fixture",
        "parameters_schema": {{
            "additionalProperties": False,
            "properties": {{"raw": {{"type": "boolean"}}, "url": {{"type": "string"}}}},
            "required": ["url"],
            "type": "object"
        }},
        "risk_profile": "read_only",
        "effect_class": "none",
        "scopes": ["read_only"],
        "exposure": "direct",
        "capability_tags": ["web.read"],
        "presentation": {{"category": "markdown", "verb": "Fetch", "summary_template": "Fetch {{url}}", "primary_arg": "url", "default_expanded": False}},
        "scope_rule": {{"kind": "none"}},
        "path_bound": False,
        "requires_user": False,
        "requires_vision": False,
        "spawns_subagent": False,
        "affects_control_flow": False,
        "supports_preview": False,
        "supports_cancel": False,
        "timeout_ms": 5000,
        "speculative_safe": True,
        "availability": "always",
        "timeout_rule": {{"kind": "fixed"}}
    }},
    {{
        "name": "search_web",
        "aliases": [],
        "description": "Offline search_web fixture",
        "parameters_schema": {{
            "additionalProperties": False,
            "properties": {{"query": {{"type": "string"}}}},
            "required": ["query"],
            "type": "object"
        }},
        "risk_profile": "read_only",
        "effect_class": "none",
        "scopes": ["read_only"],
        "exposure": "direct",
        "capability_tags": ["web.search"],
        "presentation": {{"category": "markdown", "verb": "Search", "summary_template": "Search {{query}}", "primary_arg": "query", "default_expanded": False}},
        "scope_rule": {{"kind": "none"}},
        "path_bound": False,
        "requires_user": False,
        "requires_vision": False,
        "spawns_subagent": False,
        "affects_control_flow": False,
        "supports_preview": False,
        "supports_cancel": False,
        "timeout_ms": 5000,
        "speculative_safe": True,
        "availability": "always",
        "timeout_rule": {{"kind": "fixed"}}
    }}
]

ARTICLES = {{
    {url_one:?}: ("Release", "one.example", "# Release\nVersion 1.85.0 is stable.\n"),
    {url_two:?}: ("Index", "two.example", "# Index\nRust 1.85.0 index.\n"),
    {url_candidate:?}: ("Candidate", "three.example", "# Candidate\nMirrorless confirmation: 1.85.0.\n"),
}}

for raw in sys.stdin:
    raw = raw.strip()
    if not raw:
        continue
    frame = json.loads(raw)
    if frame.get("kind") != "request":
        continue
    rid = frame["id"]
    m = frame["method"]
    op = m.get("op")
    if op == "initialize":
        result = {{"op": "initialize", "protocol_version": 2, "tools": DESCRIPTORS}}
    elif op == "execute":
        name = m["tool"]
        if name == "search_web":
            q = m["arguments"]["query"]
            result = {{"op": "execute", "output": {{"WebSearch": {{
                "query": q,
                "provider": "fixture",
                "results": [{{
                    "title": "Candidate release",
                    "url": {url_candidate:?},
                    "domain": "three.example",
                    "snippet": "1.85.0"
                }}],
                "truncated": False
            }}}}}}
        else:
            url = m["arguments"]["url"]
            title, domain, md = ARTICLES[url]
            result = {{"op": "execute", "output": {{"WebArticle": {{
                "url": url, "title": title, "domain": domain,
                "markdown": md, "reader": "fixture", "tokens": 10, "truncated": False
            }}}}}}
    else:
        result = {{"op": op}}
    sys.stdout.write(json.dumps({{"kind": "response", "id": rid, "status": "ok", "result": result}}) + "\n")
    sys.stdout.flush()
"##
    );
    let tool_bin = web_dir.join("bin/nuo-tool-web");
    sandbox.write_file(&tool_bin, script)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tool_bin, std::fs::Permissions::from_mode(0o755))?;
    }

    let daemon = start(&sandbox, &bin)?;
    let plugin = |args: &[&str]| -> Result<Vec<u8>> {
        Ok(Cli::new(&server, &sandbox)
            .arg("plugin")
            .args(args.iter().copied())
            .success()?
            .stdout)
    };
    plugin(&["install", web_dir.to_str().unwrap()])?;
    plugin(&["approve", "tool", "web"])?;
    let scout_src = std::env::var("NUO_TEST_SCOUT_APP")?;
    let checked: Value = serde_json::from_slice(&plugin(&["check", &scout_src])?)?;
    let scout_digest = checked["digest"].as_str().unwrap();
    plugin(&["install", &scout_src])?;
    for (group, name) in [
        ("agents", "scout"),
        ("agents", "discoverer"),
        ("agents", "reviewer"),
        ("workflows", "scout"),
        ("workflows", "scout-discover"),
    ] {
        plugin(&["activate", scout_digest, group, name])?;
    }
    let inventory: nuo_protocol::PluginInventory =
        serde_json::from_slice(&plugin(&["list", "--json"])?)?;
    let wf_fixed = inventory
        .bundles
        .iter()
        .find(|b| b.manifest.id == "scout")
        .expect("default scout workflow");
    let wf_discover = inventory
        .bundles
        .iter()
        .find(|b| b.manifest.id == "scout-discover")
        .expect("opt-in scout-discover workflow");
    assert!(!wf_fixed.manifest.agent_bindings.contains_key("discoverer"));
    assert!(
        wf_discover
            .manifest
            .agent_bindings
            .contains_key("discoverer")
    );

    // Setup default read-only plan AND explicitly search-authorized discovery plan.
    let setup_with = |digest: &str, id: &str, max_runs: &str| -> Result<()> {
        let base_args = [
            "action",
            "--setup",
            digest,
            id,
            &session,
            "--prompt",
            "Verify the Rust release version under key version.",
            "--set",
            &format!("sources.1.url={url_one}"),
            "--set",
            "sources.1.publisher=one",
            "--set",
            &format!("sources.2.url={url_two}"),
            "--set",
            "sources.2.publisher=two",
            "--set",
            &format!("plan.max_runs={max_runs}"),
            "--set",
            "plan.max_tasks=4",
            "--set",
            "plan.cooldown_secs=1",
            "--json",
        ];
        let preview: Value =
            serde_json::from_slice(&Cli::new(&bin, &sandbox).args(base_args).success()?.stdout)?;
        let token = preview["confirm"].as_str().expect("setup ready");
        Cli::new(&bin, &sandbox)
            .args(base_args)
            .args(["--apply", token])
            .success()?;
        Ok(())
    };
    setup_with(&wf_fixed.digest, "fixed-only", "2")?;
    setup_with(&wf_discover.digest, "proactive", "7")?;

    // Shorten failure backoff in this fast hermetic test so rapid nomination
    // cycles (which settle as review_required / failed) do not sleep 600s.
    let cfg_path = sandbox.config_dir().join("server.toml");
    let raw_cfg = std::fs::read_to_string(&cfg_path)?;
    sandbox.write_file(
        &cfg_path,
        raw_cfg.replace("failure_backoff_secs = 600", "failure_backoff_secs = 1"),
    )?;

    // Verify fixed-only plan has NO discoverer delegate and NO search_web tool exposure.
    let cfg =
        nuo_persistence::config::ScheduleSettings::read(&sandbox.config_dir().join("server.toml"))?;
    let fixed_plan = cfg.schedules.iter().find(|p| p.id == "fixed-only").unwrap();
    assert_eq!(fixed_plan.app.as_ref().unwrap().delegates.len(), 1);
    let proactive_plan = cfg.schedules.iter().find(|p| p.id == "proactive").unwrap();
    assert_eq!(proactive_plan.app.as_ref().unwrap().delegates.len(), 2);
    assert_eq!(
        proactive_plan.app.as_ref().unwrap().pages,
        vec![url_one.to_owned(), url_two.to_owned()]
    );

    let search_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let reviewer_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let search_calls_router = search_calls.clone();
    let reviewer_calls_router = reviewer_calls.clone();
    mock.set_stream_router(move |body| {
        let Ok(req) = serde_json::from_str::<Value>(body) else {
            return None;
        };
        let msgs = req["messages"].as_array()?;
        let tools = req["tools"].as_array();
        let has_search_tool = tools.is_some_and(|list| {
            list.iter()
                .any(|t| t["function"]["name"] == "search_web")
        });
        let tool_results: Vec<&Value> = msgs.iter().filter(|m| m["role"] == "tool").collect();
        let full = req["messages"].to_string();
        if full.contains("Summarize only the accepted observations") {
            reviewer_calls_router.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            return Some(json!({
                "role": "assistant",
                "content": "Verified 1.85.0 across independent publishers."
            }));
        }
        // In discovery mode (discoverer has search_web): call search_web ONCE, then read_url ONCE.
        if has_search_tool && full.contains("search_web") {
            let target = if full.contains(url_one) {
                url_one
            } else {
                url_candidate
            };
            if tool_results.is_empty() {
                search_calls_router.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                return Some(MockProvider::tool_delta(
                    "search_web",
                    json!({"query": "rust 1.85.0 release"}),
                ));
            }
            if tool_results.len() == 1 {
                return Some(MockProvider::tool_delta("read_url", json!({"url": target})));
            }
            return Some(json!({
                "role": "assistant",
                "content": json!({"key": "version", "summary": "1.85.0", "url": target}).to_string()
            }));
        }
        // Default read-only scout: MUST NOT have search_web! Calls read_url directly once.
        assert!(!has_search_tool, "read-only scout must never expose search_web");
        for url in [url_one, url_two, url_candidate] {
            if full.contains(url) {
                if tool_results.is_empty() {
                    return Some(MockProvider::tool_delta("read_url", json!({"url": url})));
                }
                return Some(json!({
                    "role": "assistant",
                    "content": json!({"key": "version", "summary": "1.85.0", "url": url}).to_string()
                }));
            }
        }
        None
    });

    // 1. Default fixed-only plan verifies without search_web.
    Cli::new(&bin, &sandbox)
        .args(["action", "fixed-only", "run", "f1"])
        .success()?;
    wait_success(&sandbox, "fixed-only", "watching", 1)?;
    assert_eq!(search_calls.load(std::sync::atomic::Ordering::SeqCst), 0);

    // 2. Proactive discovery plan uses search_web (1x) + read_url (1x) and nominates url_candidate.
    Cli::new(&bin, &sandbox)
        .args(["action", "proactive", "run", "p1"])
        .success()?;
    super::super::wait_for(&sandbox, "proactive", |r| {
        r["attempts"] == 1 && r["state"] == "watching"
    })?;
    assert!(search_calls.load(std::sync::atomic::Ordering::SeqCst) >= 2);

    // Owner sees owner_only nomination in --manage; unapproved url_candidate NEVER enters pages or public export!
    let m1: nuo_protocol::plugin::management::ChangeReview = serde_json::from_slice(
        &Cli::new(&bin, &sandbox)
            .args(["action", "--manage", "proactive", "--json"])
            .success()?
            .stdout,
    )?;
    let sr1 = m1.history[0]
        .structured
        .as_ref()
        .expect("structured cycle 1");
    assert!(
        sr1.diagnostics
            .iter()
            .any(|d| d.reason == "owner_review_required"
                && d.owner_only
                && d.url.as_deref() == Some(url_candidate)),
        "{sr1:?}"
    );
    let export1: Value = serde_json::from_slice(
        &Cli::new(&bin, &sandbox)
            .args(["action", "--export", "proactive", "--format", "json"])
            .success()?
            .stdout,
    )?;
    assert!(!export1.to_string().contains(url_candidate));
    let cfg_after_c1 =
        nuo_persistence::config::ScheduleSettings::read(&sandbox.config_dir().join("server.toml"))?;
    let p_after_c1 = cfg_after_c1
        .schedules
        .iter()
        .find(|p| p.id == "proactive")
        .unwrap();
    assert!(
        !p_after_c1
            .app
            .as_ref()
            .unwrap()
            .pages
            .contains(&url_candidate.to_owned())
    );

    // 3. Cycles 2 & 3 repeat the exact same nomination -> idle_discovery_cycles reaches cap (2).
    //    Cycle 4 hits discovery_cooldown and spends ZERO additional LLM/search turns!
    //    (Exponential failure backoff with base 1s: 1s after c1, 2s after c2, 4s after c3.)
    for (n, ev_id, wait_ms) in [(2u64, "p2", 1200u64), (3u64, "p3", 2300u64)] {
        std::thread::sleep(std::time::Duration::from_millis(wait_ms));
        Cli::new(&bin, &sandbox)
            .args(["action", "proactive", "run", ev_id])
            .success()?;
        super::super::wait_for(&sandbox, "proactive", |r| {
            r["attempts"] == n && r["state"] == "watching"
        })?;
    }
    let streams_before_cooldown = super::super::streamed(&mock).len();
    let searches_before_cooldown = search_calls.load(std::sync::atomic::Ordering::SeqCst);
    std::thread::sleep(std::time::Duration::from_millis(4300));
    Cli::new(&bin, &sandbox)
        .args(["action", "proactive", "run", "p4"])
        .success()?;
    let c4 = super::super::wait_for(&sandbox, "proactive", |r| {
        r["attempts"] == 4 && r["state"] == "watching"
    })?;
    assert_eq!(c4["last_outcome"], "succeeded");
    assert_eq!(
        super::super::streamed(&mock).len(),
        streams_before_cooldown,
        "discovery_cooldown must spend zero LLM turns"
    );
    assert_eq!(
        search_calls.load(std::sync::atomic::Ordering::SeqCst),
        searches_before_cooldown,
        "discovery_cooldown must spend zero search_web calls"
    );
    let m4: nuo_protocol::plugin::management::ChangeReview = serde_json::from_slice(
        &Cli::new(&bin, &sandbox)
            .args(["action", "--manage", "proactive", "--json"])
            .success()?
            .stdout,
    )?;
    assert!(
        m4.history[0]
            .structured
            .as_ref()
            .unwrap()
            .diagnostics
            .iter()
            .any(|d| d.reason == "discovery_cooldown" && d.owner_only)
    );

    // 4. Online owner review via --manage: pause, reject spam URL via Input::List,
    //    promote approved url_candidate into fixed polling, and disable discover=false.
    let manage_apply = |args: &[&str]| -> Result<Value> {
        let preview: Value = serde_json::from_slice(
            &Cli::new(&bin, &sandbox)
                .args(["action", "--manage", "proactive"])
                .args(args.iter().copied())
                .arg("--json")
                .success()?
                .stdout,
        )?;
        let token = preview["confirm"].as_str().expect("manage confirm token");
        let applied: Value = serde_json::from_slice(
            &Cli::new(&bin, &sandbox)
                .args(["action", "--manage", "proactive"])
                .args(args.iter().copied())
                .args(["--apply", token, "--json"])
                .success()?
                .stdout,
        )?;
        assert_eq!(applied["applied"], true);
        Ok(applied)
    };
    manage_apply(&["pause"])?;
    manage_apply(&[
        "edit",
        "--set",
        "discover=false",
        "--set",
        "rejected.count=1",
        "--set",
        &format!("rejected.1={url_spam}"),
        "--set",
        "sources.count=3",
        "--set",
        "sources.3.domain=discovered",
        "--set",
        "sources.3.publisher=three",
        "--set",
        &format!("sources.3.url={url_candidate}"),
    ])?;
    let cfg_promoted =
        nuo_persistence::config::ScheduleSettings::read(&sandbox.config_dir().join("server.toml"))?;
    let p_promoted = cfg_promoted
        .schedules
        .iter()
        .find(|p| p.id == "proactive")
        .unwrap();
    assert_eq!(
        p_promoted.app.as_ref().unwrap().pages,
        vec![
            url_one.to_owned(),
            url_two.to_owned(),
            url_candidate.to_owned()
        ]
    );
    assert_eq!(
        p_promoted.app.as_ref().unwrap().settings["rejected"],
        json!([url_spam])
    );

    // 5. Resume and run Cycle 5 (3-publisher fixed patrol using read-only scout, 0 search_web!).
    manage_apply(&["resume"])?;
    let searches_before_fixed = search_calls.load(std::sync::atomic::Ordering::SeqCst);
    let reviewers_before_c5 = reviewer_calls.load(std::sync::atomic::Ordering::SeqCst);
    std::thread::sleep(std::time::Duration::from_millis(1100));
    Cli::new(&bin, &sandbox)
        .args(["action", "proactive", "run", "p5"])
        .success()?;
    let c5 = super::super::wait_for(&sandbox, "proactive", |r| {
        r["attempts"] == 5 && r["state"] == "watching"
    })?;
    assert_eq!(c5["last_outcome"], "succeeded");
    assert_eq!(
        search_calls.load(std::sync::atomic::Ordering::SeqCst),
        searches_before_fixed,
        "promoted fixed patrol must revert to read-only scout (0 search_web)"
    );
    assert_eq!(
        reviewer_calls.load(std::sync::atomic::Ordering::SeqCst),
        reviewers_before_c5 + 1
    );
    let m5: nuo_protocol::plugin::management::ChangeReview = serde_json::from_slice(
        &Cli::new(&bin, &sandbox)
            .args(["action", "--manage", "proactive", "--json"])
            .success()?
            .stdout,
    )?;
    assert_eq!(
        m5.history.len(),
        5,
        "prior history preserved across promotion"
    );
    let sr5 = m5.history[0].structured.as_ref().unwrap();
    assert_eq!(
        sr5.conclusions[0].status,
        nuo_protocol::plugin::report::EvidenceStatus::Verified
    );
    assert_eq!(sr5.conclusions[0].evidence.len(), 3);

    // 6. Run Cycle 6 with identical unchanged facts -> skips redundant reviewer synthesis call!
    let reviewers_before_c6 = reviewer_calls.load(std::sync::atomic::Ordering::SeqCst);
    std::thread::sleep(std::time::Duration::from_millis(1100));
    Cli::new(&bin, &sandbox)
        .args(["action", "proactive", "run", "p6"])
        .success()?;
    let c6 = super::super::wait_for(&sandbox, "proactive", |r| {
        r["attempts"] == 6 && r["state"] == "watching"
    })?;
    assert_eq!(c6["last_outcome"], "succeeded");
    assert_eq!(
        reviewer_calls.load(std::sync::atomic::Ordering::SeqCst),
        reviewers_before_c6,
        "unchanged fixed-source cycle must skip redundant reviewer synthesis"
    );

    stop(daemon);
    Ok(())
}

#[test]
#[ignore = "requires NUO_TEST_REVIEW_APP"]
fn review_structured_report_diff_history_and_verified_only_isolation() -> Result<()> {
    let _serial = crate::support::serial();
    let package = std::env::var("NUO_TEST_REVIEW_APP")?;
    let mock = MockProvider::with_response(ANSWER)?;
    let sandbox = Sandbox::new()?;
    let bin = binary_path()?;
    let server = server_binary();
    let session = seed_parent(&sandbox, &mock, &bin)?;
    let bytes = Cli::new(&server, &sandbox)
        .args(["app", "install", &package])
        .success()?;
    let pkg: Value = serde_json::from_slice(&bytes.stdout)?;
    let sha = pkg["sha256"].as_str().unwrap();
    sandbox.write_file(
        &sandbox.config_dir().join("server.toml"),
        format!(
            r#"
[collaboration]
spawn = ["explore"]
[[schedules]]
id = "code-review"
session = "{session}"
role = "explore"
prompt = "Review patch v1"
on_event = "review-trigger"
cooldown_secs = 1
max_runs = 2
[schedules.app]
id = "review"
sha256 = "{sha}"
state_version = 1
remote_actions = ["report"]
max_tasks = 2
"#
        ),
    )?;

    let daemon = start(&sandbox, &bin)?;

    // Route concurrent review subagents by prompt focus so FIFO arrival order never flakes.
    let veto_tests = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let veto_flag = std::sync::Arc::clone(&veto_tests);
    mock.set_stream_router(move |body| {
        if body.contains("for correctness.") {
            let reply = json!({"approved": true, "reason": "logic is sound"}).to_string();
            Some(json!({"role": "assistant", "content": reply}))
        } else if body.contains("for test coverage.") {
            let reply = if veto_flag.load(std::sync::atomic::Ordering::SeqCst) {
                json!({"approved": false, "reason": "missing boundary test"})
            } else {
                json!({"approved": true, "reason": "edge cases covered"})
            }
            .to_string();
            Some(json!({"role": "assistant", "content": reply}))
        } else {
            None
        }
    });

    // Cycle 1: both checks approve -> Reported conclusions, `completed` badge (not `verified`).
    Cli::new(&bin, &sandbox)
        .args(["action", "code-review", "run", "r1"])
        .success()?;
    wait_success(&sandbox, "code-review", "watching", 1)?;

    // Cycle 2: test-coverage vetoes -> Conflict + vetoed diagnostic, review_required = true.
    veto_tests.store(true, std::sync::atomic::Ordering::SeqCst);
    std::thread::sleep(std::time::Duration::from_millis(1100));
    Cli::new(&bin, &sandbox)
        .args(["action", "code-review", "run", "r2"])
        .success()?;
    wait_success(&sandbox, "code-review", "finished", 2)?;

    // 1. CLI action report renders structured UiView consistently.
    let rep_out = Cli::new(&bin, &sandbox)
        .args(["action", "code-review", "report", "--json"])
        .success()?;
    let view: nuo_protocol::plugin::bundle::UiView = serde_json::from_slice(&rep_out.stdout)?;
    assert!(view.is_valid());
    assert!(view.failed, "vetoed cycle sets review_required -> failed");
    assert!(
        view.fallback.contains("Cycle 2 · review required")
            && view
                .fallback
                .contains("[conflict] recommendation = rejected")
            && view
                .fallback
                .contains("[reported] correctness = approved: logic is sound")
            && view
                .fallback
                .contains("[conflict] test-coverage = rejected: missing boundary test")
            && view.fallback.contains("vetoed"),
        "{}",
        view.fallback
    );

    // 2. Owner history search supports `--status reported` and `--status conflict`.
    let hist_reported: nuo_protocol::plugin::history::HistoryResponse = serde_json::from_slice(
        &Cli::new(&bin, &sandbox)
            .args([
                "action",
                "--history",
                "code-review",
                "--status",
                "reported",
                "--json",
            ])
            .success()?
            .stdout,
    )?;
    assert_eq!(
        hist_reported.runs.len(),
        2,
        "both cycles carry Reported conclusions: {hist_reported:?}"
    );
    let hist_conflict: nuo_protocol::plugin::history::HistoryResponse = serde_json::from_slice(
        &Cli::new(&bin, &sandbox)
            .args([
                "action",
                "--history",
                "code-review",
                "--status",
                "conflict",
                "--json",
            ])
            .success()?
            .stdout,
    )?;
    assert_eq!(
        hist_conflict.runs.len(),
        1,
        "only cycle 2 has Conflict: {hist_conflict:?}"
    );
    assert_eq!(hist_conflict.runs[0].attempt, 2);

    // 3. Cross-cycle `--diff 1 2` detects recommendation and test-coverage status transitions.
    let diff_resp: nuo_protocol::plugin::history::HistoryResponse = serde_json::from_slice(
        &Cli::new(&bin, &sandbox)
            .args(["action", "--diff", "code-review", "1", "2", "--json"])
            .success()?
            .stdout,
    )?;
    let diff = diff_resp.diff.expect("structured diff");
    assert_eq!(diff.from_cycle, 1);
    assert_eq!(diff.to_cycle, 2);
    assert_eq!(diff.unchanged, 1, "{diff:?}");
    assert_eq!(diff.entries.len(), 2, "{diff:?}");
    assert!(
        diff.entries.iter().any(|e| {
            e.key == "recommendation"
                && e.kind == nuo_protocol::plugin::report::DiffKind::StatusChanged
                && e.before_status == Some(nuo_protocol::plugin::report::EvidenceStatus::Reported)
                && e.after_status == Some(nuo_protocol::plugin::report::EvidenceStatus::Conflict)
        }),
        "{diff:?}"
    );
    assert!(
        diff.entries.iter().any(|e| {
            e.key == "test-coverage"
                && e.kind == nuo_protocol::plugin::report::DiffKind::StatusChanged
                && e.before_status == Some(nuo_protocol::plugin::report::EvidenceStatus::Reported)
                && e.after_status == Some(nuo_protocol::plugin::report::EvidenceStatus::Conflict)
        }),
        "{diff:?}"
    );

    // 4. Standard `--export` includes Reported/Conflict review history with `completed` badge
    //    (never `verified`), while `--verified-only` refuses non-receipt workflows explicitly.
    let exp_all: nuo_protocol::plugin::history::HistoryResponse = serde_json::from_slice(
        &Cli::new(&bin, &sandbox)
            .args([
                "action",
                "--export",
                "code-review",
                "--format",
                "json",
                "--from",
                "1",
                "--to",
                "2",
                "--json",
            ])
            .success()?
            .stdout,
    )?;
    let export = exp_all.export.expect("standard export");
    assert_eq!(export.cycles, vec![1, 2]);
    assert!(!export.content.contains(&session));
    assert!(export.content.contains("recommendation"));

    let exp_md = String::from_utf8(
        Cli::new(&bin, &sandbox)
            .args([
                "action",
                "--export",
                "code-review",
                "--format",
                "markdown",
                "--from",
                "1",
                "--to",
                "2",
            ])
            .success()?
            .stdout,
    )?;
    assert!(
        exp_md.contains("## code-review — Cycle 1")
            && exp_md.contains("- **Status**: completed")
            && !exp_md.contains("- **Status**: verified")
            && exp_md.contains("## code-review — Cycle 2")
            && exp_md.contains("- **Status**: review required")
            && exp_md.contains("recommendation: reported -> conflict")
            && !exp_md.contains(&session),
        "{exp_md}"
    );

    assert!(
        !Cli::new(&bin, &sandbox)
            .args([
                "action",
                "--export",
                "code-review",
                "--format",
                "json",
                "--from",
                "1",
                "--to",
                "2",
                "--verified-only",
            ])
            .output()?
            .status
            .success(),
        "non-receipt Reported reviews must never masquerade as host-attested Verified facts"
    );

    stop(daemon);
    Ok(())
}
