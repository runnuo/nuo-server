use super::*;
use nuo_app_sdk::{Artifact, MAX_ARTIFACT_BYTES, Observation, Receipt};
use serde_json::json;

fn fixture(body: &str) -> Files {
    Files {
        assets: Default::default(),
        bundle: false,
        spec: br#"id="example"
abi=2
state_version=1
version="1"
roles=["explore"]
"#
        .to_vec(),
        module: wat::parse_str(format!("(module {body})")).unwrap(),
    }
}

fn event() -> Event {
    Event {
        change: None,
        abi: ABI,
        instance: "audit".into(),
        cycle: 1,
        started: 1000,
        now: 1001,
        interval_secs: Some(60),
        objective: "release".into(),
        settings: json!({
           "sources":[{"url":"https://one.example/a","publisher":"one","domain":"docs"},
           {"url":"https://two.example/b","publisher":"two","domain":"news"}],
           "max_deferrals":1,"ttl_secs":600
        }),
        state: json!(null),
        pages: vec![
            "https://one.example/a".into(),
            "https://two.example/b".into(),
        ],
        remaining: 3,
        results: vec![],
    }
}

#[test]
fn contract_requires_bounded_memory_exact_exports_and_no_imports() {
    for body in [
        r#"(import "env" "clock" (func))"#,
        r#"(memory (export "memory") 257)"#,
        "",
    ] {
        assert!(fixture(body).compile().is_err())
    }
    let mut files = fixture("");
    let before = files.digest();
    files.spec.push(b' ');
    assert_ne!(files.digest(), before);
}

#[test]
fn invalid_pointers_loops_and_malformed_actions_are_failures() {
    for body in [
        "i64.const 1",
        "i64.const -4294967295",
        "(loop br 0) unreachable",
        "i64.const 0",
    ] {
        let files = fixture(&format!(
            r#"(memory (export "memory") 1)
      (func (export "nuo_input") (param i32) (result i32) i32.const 1)
      (func (export "nuo_decide") (result i64) {body})"#
        ));
        assert!(files.compile().unwrap().decide(&event()).is_err())
    }
}

#[test]
#[ignore = "requires NUO_TEST_SCOUT_APP"]
fn two_publisher_guest_and_model_free_recheck() {
    let dir = PathBuf::from(std::env::var_os("NUO_TEST_SCOUT_APP").unwrap());
    let package = Files::load(&dir.join("workflows/scout"))
        .unwrap()
        .compile()
        .unwrap();
    let mut e = event();
    let Action::Batch { runs } = package.decide(&e).unwrap() else {
        panic!()
    };
    assert_eq!(runs.len(), 2);
    for (run, url) in runs
        .iter()
        .zip(["https://one.example/a", "https://two.example/b"])
    {
        assert_eq!(run.role, "scout");
        assert!(run.prompt.contains(url));
        e.results.push(Receipt {
            role: "scout".into(),
            answer: Some(json!({"url":url,"key":"version","summary":"1.0"}).to_string()),
            observation: Some(Observation {
                url: url.into(),
                digest: "a".repeat(64),
                quoted_fields: vec!["summary".into()],
            }),
            read_status: Some(nuo_app_sdk::ReadStatus::Confirmed),
            observed_at: Some(1000),
            ..Default::default()
        });
        e.remaining -= 1;
    }
    assert!(matches!(package.decide(&e).unwrap(),Action::Run{role,..} if role=="reviewer"));
    e.results.push(Receipt {
        role: "reviewer".into(),
        answer: Some("Version 1.0".into()),
        observation: None,
        read_status: None,
        observed_at: Some(1001),
        ..Default::default()
    });
    e.remaining -= 1;
    let Action::Commit {
        state,
        success: true,
        findings,
        structured_report,
        ..
    } = package.decide(&e).unwrap()
    else {
        panic!()
    };
    let sr = structured_report.expect("scout emits structured report");
    assert_eq!(sr.conclusions.len(), 1);
    assert_eq!(
        sr.conclusions[0].status,
        nuo_app_sdk::EvidenceStatus::Verified
    );
    assert_eq!(sr.conclusions[0].evidence.len(), 2);
    assert_eq!(findings.len(), 1);
    assert_eq!(findings[0].key, "version");
    assert_eq!(state["facts"]["version"], "1.0");
    e.state = state;
    e.remaining = 3;
    e.cycle += 1;
    e.started += 60;
    e.now += 60;
    let old = std::mem::take(&mut e.results);
    for mut item in old.into_iter().take(2) {
        assert!(matches!(package.decide(&e).unwrap(), Action::Read { .. }));
        item.answer = None;
        e.results.push(item);
    }
    let Action::Commit {
        state,
        success: true,
        findings,
        ..
    } = package.decide(&e).unwrap()
    else {
        panic!()
    };
    assert!(findings.is_empty());
    assert_eq!(state["deferred"], 1);
    assert_eq!(state["checked_at"], 1000);
}

#[test]
fn original_abi_keeps_single_runs_and_rejects_new_actions() {
    for (action, allowed) in [
        (
            json!({"action":"run","role":"explore","prompt":"original"}),
            true,
        ),
        (
            json!({"action":"commit","state":null,"success":true,"report":"original"}),
            true,
        ),
        (
            json!({"action":"batch","runs":[{"role":"explore","prompt":"new"}]}),
            false,
        ),
        (
            json!({"action":"commit","state":null,"success":true,"report":"new","findings":[{"key":"a","url":"https://a.example/","summary":"new","priority":"normal"}]}),
            false,
        ),
    ] {
        let data = action.to_string();
        let mut files = fixture(&format!(
            r#"(memory (export "memory") 1)
            (data (i32.const 0) {data:?})
            (func (export "nuo_input") (param i32) (result i32) i32.const 1024)
            (func (export "nuo_decide") (result i64) i64.const {})"#,
            data.len()
        ));
        files.spec = String::from_utf8(files.spec)
            .unwrap()
            .replace("abi=2", "abi=1")
            .into_bytes();
        let package = files.compile().unwrap();
        let mut e = event();
        assert!(package.decide(&e).is_err());
        e.abi = 1;
        assert_eq!(package.decide(&e).is_ok(), allowed);
    }
}

#[test]
fn only_abi4_accepts_bounded_successful_tool_artifacts() {
    let data = json!({"action":"run","role":"explore","prompt":"ok"}).to_string();
    for abi in [1, ABI, ABI_V3, ABI_V4] {
        let mut files = fixture(&format!(
            r#"(memory (export "memory") 1)
            (data (i32.const 0) {data:?})
            (func (export "nuo_input") (param i32) (result i32) i32.const 1024)
            (func (export "nuo_decide") (result i64) i64.const {})"#,
            data.len()
        ));
        files.spec = String::from_utf8(files.spec)
            .unwrap()
            .replace("abi=2", &format!("abi={abi}"))
            .into_bytes();
        let package = files.compile().unwrap();
        let mut e = event();
        e.abi = abi;
        e.results.push(Receipt {
            role: "explore".into(),
            tool: Some("read".into()),
            ok: Some(true),
            ..Default::default()
        });
        assert_eq!(package.decide(&e).is_ok(), abi >= ABI_V3);
        e.results[0].role = "undeclared".into();
        assert!(package.decide(&e).is_err());
        e.results[0].role = "explore".into();
        e.results[0].tool = Some("execute_command".into());
        assert!(package.decide(&e).is_err());
        e.results[0].tool = Some("read".into());
        for artifact in [Artifact::json(json!(null)), Artifact::TooLarge] {
            e.results[0].artifact = Some(artifact);
            assert_eq!(package.decide(&e).is_ok(), abi == ABI_V4);
        }
        e.results[0].ok = Some(false);
        assert!(package.decide(&e).is_err());
        e.results[0].ok = Some(true);
        e.results[0].role = "other".into();
        assert!(package.decide(&e).is_err());
        e.results[0].role = "explore".into();
        e.results[0].artifact = Some(Artifact::Json {
            value: json!("x".repeat(MAX_ARTIFACT_BYTES)),
        });
        assert!(package.decide(&e).is_err());
    }
}

#[test]
fn native_plugins_are_data_only_and_refuse_unexpected_receipts() {
    let source = tempfile::tempdir().unwrap();
    let spec = r#"schema_version=1
id="pair"
version="1.0.0"
name="Pair"
description="Run two agents"
[orchestration]
strategy="pipeline"
agents=["first","second"]
abi=2
state_version=1
[[actions]]
id="show"
title="Status"
operation="status"
"#;
    fs::write(source.path().join("plugin.toml"), spec).unwrap();
    let out = tempfile::tempdir().unwrap();
    pack(source.path(), Some(out.path())).unwrap();
    let packed = out.path().join("pair");
    let package = Files::load(&packed).unwrap().compile().unwrap();
    let mut e = event();
    e.remaining = 1;
    assert!(matches!(
        package.decide(&e).unwrap(),
        Action::Commit { success: false, .. }
    ));
    e.remaining = 2;
    assert!(matches!(package.decide(&e).unwrap(),Action::Run{role,..} if role=="first"));
    e.results.push(Receipt {
        role: "first".into(),
        answer: Some("summary".into()),
        observation: None,
        read_status: None,
        observed_at: None,
        ..Default::default()
    });
    e.remaining = 1;
    assert!(
        matches!(package.decide(&e).unwrap(),Action::Run{role,prompt} if role=="second" && prompt.contains("summary"))
    );
    e.results[0].role = "other".into();
    assert!(package.decide(&e).is_err());
    fs::write(packed.join("app.wasm"), b"unused").unwrap();
    assert!(Files::load(&packed).is_err());
}

#[test]
fn legacy_template_paths_are_preserved_when_packed() {
    let src = tempfile::tempdir().unwrap();
    let dir = src.path();
    fs::write(
        dir.join("plugin.toml"),
        r#"schema_version=1
id="legacy"
name="Legacy"
version="1.0.0"
description="Use legacy template paths"
role_templates=["reader"]
[orchestration]
roles=["reader"]
state_version=1
abi=2
[[actions]]
id="show"
title="Show"
operation="status"
"#,
    )
    .unwrap();
    let agent = dir.join("roles/reader");
    fs::create_dir_all(&agent).unwrap();
    fs::write(
        agent.join("role.toml"),
        "schema_version=5\nid='reader'\n[permissions]\nconfined=true\n",
    )
    .unwrap();
    fs::write(dir.join("app.wasm"), fixture("").module).unwrap();
    let files = Files::load(dir).unwrap();
    let out = tempfile::tempdir().unwrap();
    // Historical assets can still be read and copied under their digest,
    // but a fresh publication must include complete template metadata.
    assert!(
        pack(dir, None)
            .unwrap_err()
            .contains("roles/reader/role.toml")
    );
    let dest = out.path().join("legacy");
    files.publish(out.path(), &dest).unwrap();
    assert!(dest.join("roles/reader/role.toml").is_file());
    assert_eq!(Files::load(&dest).unwrap().digest(), files.digest());
    fs::create_dir(dir.join("agents")).unwrap();
    assert!(Files::load(dir).is_err());
}

#[test]
fn preset_inputs_must_reproduce_exact_page_permissions() {
    let src = tempfile::tempdir().unwrap();
    let dir = src.path();
    fs::write(
        dir.join("plugin.toml"),
        r#"schema_version=1
id="example"
name="Example"
version="1"
preset=true
[orchestration]
agents=["explore"]
state_version=1
abi=2
[[actions]]
id="run"
title="Run"
operation="trigger"
[inputs.feeds]
kind="records"
label="Feeds"
min=1
max=2
[inputs.feeds.columns.link]
label="Link"
page=true
max_bytes=128
"#,
    )
    .unwrap();
    fs::write(dir.join("app.wasm"), fixture("").module).unwrap();
    let example = format!(
        r#"[[schedules]]
id="example"
enabled=false
session="REPLACE_SESSION"
agent="explore"
prompt="check"
every_secs=600
max_runs=1
[schedules.app]
id="example"
sha256="{}"
state_version=1
max_tasks=1
pages=["https://one.example/post"]
[schedules.app.settings]
feeds=[{{link="https://one.example/post"}}]
"#,
        "0".repeat(64)
    );
    let file = dir.join("example.toml");
    fs::write(&file, &example).unwrap();
    let loaded = Files::load(dir).unwrap();
    let defaults = loaded
        .assets
        .input_defaults(&loaded.declaration().unwrap())
        .unwrap();
    assert_eq!(defaults["feeds.1.link"], "https://one.example/post");
    for invalid in [
        example.replacen("one.example", "two.example", 1),
        example.replace("link=", "extra=true,link="),
        example.replace("feeds=", "missing="),
    ] {
        fs::write(&file, invalid).unwrap();
        assert!(Files::load(dir).is_err());
    }
}
