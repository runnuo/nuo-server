//! The authoring loop must work without a daemon, provider or installed packages.
#![allow(clippy::unwrap_used)]
use nuo_plugin_host::{
    author,
    lifecycle::{
        pack,
        verify::{Inputs, run},
    },
};
use std::fs;

#[test]
fn verify_exercises_abi4_tool_receipts_without_calling_tools() {
    use serde_json::json;

    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("audit");
    fs::create_dir(&dir).unwrap();
    let auditor = tmp.path().join("auditor");
    fs::create_dir(&auditor).unwrap();
    let agent = auditor.join("agent.toml");
    let manifest = r#"schema_version=5
id="auditor"
name="Auditor"
version="1.0.0"
description="Local auditor"
instructions="Read"
[dependencies]
tools=["corpus"]
[capabilities]
tools=["lookup"]
[bindings.tools.lookup]
package="corpus"
version="^1"
"#;
    fs::write(&agent, manifest).unwrap();
    let corpus = tmp.path().join("corpus");
    fs::create_dir_all(corpus.join("bin")).unwrap();
    fs::write(corpus.join("bin/demo"), "never executed").unwrap();
    fs::write(
        corpus.join("tool.toml"),
        r#"schema_version=1
id="corpus"
name="Corpus"
version="1.2.0"
description="Lookup"
runtime="stdio"
command=["bin/demo"]
[permissions]
confined=true
[provides]
tools=["lookup"]
"#,
    )
    .unwrap();
    let cases = dir.join("cases.json");
    let check_case = |abi: u32, role: &str, tool: &str, previous: (&str, &str)| {
        let builtin = if role == "debug" { "debug" } else { "explore" };
        fs::write(
            dir.join("plugin.toml"),
            format!(
                r#"schema_version=1
id="audit"
name="Audit"
version="1.0.0"
description="Offline workflow"
[orchestration]
abi={abi}
agents=["{builtin}","auditor"]
state_version=1
[[actions]]
id="show"
title="Status"
operation="status"
"#
            ),
        )
        .unwrap();
        let action = json!({"action":"tool","role":role,"tool":tool,"arguments":{}});
        let data = action.to_string();
        let guest = wat::parse_str(format!(
            r#"(module
                (memory (export "memory") 1)
                (data (i32.const 0) {data:?})
                (func (export "nuo_input") (param i32) (result i32) i32.const 1024)
                (func (export "nuo_decide") (result i64) i64.const {}))"#,
            data.len()
        ))
        .unwrap();
        fs::write(dir.join("app.wasm"), guest).unwrap();
        fs::write(
            &cases,
            json!([{
                "name":"structured audit","workflow":"audit",
                "event":{
                    "abi":abi,"instance":"example","cycle":1,"started":1,"now":1,
                    "objective":"check","settings":{},"state":null,"pages":[],"remaining":1,
                    "results":[{"role":previous.0,"tool":previous.1,"ok":true,
                        "artifact":{"kind":"json","value":{"answer":null}}}]
                },
                "expect":action
            }])
            .to_string(),
        )
        .unwrap();
        run(
            &dir,
            Inputs {
                cases: Some(&cases),
                dependencies: vec![&auditor, &corpus],
                ..Default::default()
            },
        )
    };
    let check = |abi, role: &str, tool: &str| check_case(abi, role, tool, ("explore", "read"));
    let valid = check(4, "explore", "read");
    assert_eq!(valid["ok"], true, "{valid}");
    let unsafe_role = check_case(4, "debug", "read", ("debug", "read"));
    assert_eq!(
        unsafe_role["errors"][0]["stage"], "dependency",
        "{unsafe_role}"
    );
    let undeclared_receipt = check_case(4, "explore", "read", ("auditor", "lookup"));
    assert!(
        undeclared_receipt["errors"][0]["message"]
            .as_str()
            .unwrap()
            .contains("[delegation].tools"),
        "{undeclared_receipt}"
    );
    assert_eq!(
        check(3, "explore", "read")["errors"][0]["message"],
        "invalid app event"
    );
    assert_eq!(
        check(4, "outsider", "read")["errors"][0]["message"],
        "Invalid or unauthorized workflow tool request"
    );
    for (role, tool, reason) in [
        ("explore", "write_file", "Invalid or unauthorized"),
        ("explore", "lookup", "built-in agent"),
        ("auditor", "read", "[capabilities].tools"),
        ("auditor", "lookup", "[delegation].tools"),
    ] {
        let invalid = check(4, role, tool);
        assert_eq!(invalid["ok"], false);
        assert!(
            invalid["errors"][0]["message"]
                .as_str()
                .unwrap()
                .contains(reason),
            "{invalid}"
        );
    }
    fs::write(
        &agent,
        format!("{manifest}[delegation]\ntools=[\"lookup\"]\n"),
    )
    .unwrap();
    let valid = check(4, "auditor", "lookup");
    assert_eq!(valid["ok"], true, "{valid}");
    let tool = corpus.join("tool.toml");
    let can_write = fs::read_to_string(&tool)
        .unwrap()
        .replace("confined=true", "confined=true\nfs_write=true");
    fs::write(tool, can_write).unwrap();
    let invalid = check(4, "auditor", "lookup");
    assert_eq!(invalid["errors"][0]["stage"], "binding", "{invalid}");
    assert!(
        invalid["errors"][0]["message"]
            .as_str()
            .unwrap()
            .contains("fs_write")
    );
}

#[test]
fn generated_projects_have_executable_contracts_and_exact_artifacts() {
    let tmp = tempfile::tempdir().unwrap();
    for kind in ["extension", "workflow"] {
        let dir = tmp.path().join(kind);
        author::init(&dir, &["--kind".into(), kind.into()]).unwrap();
        let out = tmp.path().join("dist");
        pack(&dir, Some(&out)).unwrap();
        let release = out.join(kind);
        assert!(!release.join("cases.json").exists());
        let cases = dir.join("cases.json");
        let check = || {
            run(
                &dir,
                Inputs {
                    cases: Some(&cases),
                    artifact: Some(&release),
                    ..Default::default()
                },
            )
        };
        let verified = check();
        assert_eq!(verified["ok"], true, "{verified}");
        assert_eq!(verified["cases"], 2);
        let text = fs::read_to_string(&cases).unwrap();
        let mut changed: serde_json::Value = serde_json::from_str(&text).unwrap();
        changed[1]["expect"]["report"] = "wrong".into();
        fs::write(&cases, changed.to_string()).unwrap();
        fs::write(release.join("private"), "not declared").unwrap();
        let result = check();
        assert_eq!(result["ok"], false);
        assert_eq!(result["errors"][0]["stage"], "artifact");
        assert_eq!(result["errors"][1]["stage"], "case");
        assert!(
            result["errors"][1]["message"]
                .as_str()
                .unwrap()
                .contains("report")
        );
        fs::remove_file(release.join("private")).unwrap();
        fs::write(&cases, &text).unwrap();
        fs::write(release.join("plugin.toml"), "changed").unwrap();
        assert_eq!(check()["errors"][0]["stage"], "artifact");
        fs::write(&cases, "[]").unwrap();
        assert_eq!(check()["errors"][1]["stage"], "cases");
    }
}

#[test]
fn tool_contracts_are_checked_without_starting_native_code() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("nuo-ext-audit");
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("agent.toml"),"schema_version=5\nid='audit'\nname='Audit'\nversion='1.0.0'\ndescription='Test'\ninstructions='Read'\n[dependencies]\ntools=['web']\n[capabilities]\ntools=['read_url']\n[bindings.tools]\nread_url={package='web',version='^1'}\n").unwrap();
    let tool = tmp.path().join("web");
    fs::create_dir_all(tool.join("bin")).unwrap();
    fs::write(tool.join("bin/demo"), "never executed").unwrap();
    let release = tmp.path().join("dist");
    pack(&dir, Some(&release)).unwrap();
    fs::write(release.join("audit/keep"), "user data").unwrap();
    assert!(pack(&dir, Some(&release)).is_err());
    assert_eq!(
        fs::read_to_string(release.join("audit/keep")).unwrap(),
        "user data"
    );
    let check = |dependencies| {
        run(
            &dir,
            Inputs {
                dependencies,
                ..Default::default()
            },
        )
    };
    let missing = check(vec![]);
    assert_eq!(missing["errors"][0]["stage"], "dependency", "{missing}");
    for (version, call, ok) in [
        ("2.0.0", "read_url", false),
        ("1.0.0", "other", false),
        ("1.2.0", "read_url", true),
    ] {
        fs::write(tool.join("tool.toml"),format!("schema_version=1\nid='web'\nname='Web'\nversion='{version}'\ndescription='Reader'\nruntime='stdio'\ncommand=['bin/demo']\n[provides]\ntools=['{call}']\n")).unwrap();
        let result = check(vec![&tool]);
        assert_eq!(result["ok"], ok, "{result}");
        if !ok {
            assert_eq!(result["errors"][0]["stage"], "binding", "{result}");
        }
    }
    assert_eq!(check(vec![&tool, &tool])["ok"], false);
}
