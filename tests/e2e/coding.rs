//! Install a single confined coding extension. Model replies are deterministic,
//! but the read, versioned edit, WebAssembly execution and host journal are real.
use crate::{
    data_plugins::install,
    knowledge::Fixture,
    support::{MockProvider, Result},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::fs;

mod undo;

fn replies(f: &Fixture, before: usize) -> Result<Vec<String>> {
    let last = f
        .mock
        .requests()
        .iter()
        .skip(before)
        .filter_map(|r| r.json())
        .rfind(|r| r["stream"] == true)
        .ok_or("missing model request")?;
    Ok(last["messages"]
        .as_array()
        .ok_or("missing messages")?
        .iter()
        .filter(|m| m["role"] == "tool")
        .filter_map(|m| m["content"].as_str().map(str::to_owned))
        .collect())
}

fn edit(f: &Fixture, role: &str, replacement: &'static str) -> Result<(String, String)> {
    let before = f.mock.request_count();
    let source = fs::read_to_string(f.sandbox.workspace().join("math.wat"))?;
    let hash = format!("{:x}", Sha256::digest(&source));
    f.mock.set_stream_router(move |body| {
        let req: Value = serde_json::from_str(body).ok()?;
        let messages = req["messages"].as_array()?;
        let results: Vec<_> = messages.iter().filter(|m| m["role"] == "tool").collect();
        match results.as_slice() {
            [] => Some(MockProvider::tool_delta(
                "read_wat",
                json!({"path":"math.wat"}),
            )),
            [read] => {
                let data = read["content"]
                    .as_str()?
                    .lines()
                    .find_map(|l| serde_json::from_str::<Value>(l).ok())?;
                if data["source"].as_str()? != source {
                    return None;
                }
                // Use only the version actually sent by the read tool.
                let mut delta = MockProvider::tool_delta(
                    "checked_edit",
                    json!({
                        "path":"math.wat","expected_sha256":data["sha256"].as_str()?,
                        "old":"i32.sub","new":replacement
                    }),
                );
                delta["tool_calls"][0]["id"] = json!("edit-call");
                Some(delta)
            }
            _ => None,
        }
    });
    let (session, prompt) = f.turn_in(
        role,
        &format!("Try {replacement} in math.wat"),
        f.sandbox.workspace(),
    )?;
    assert!(prompt.contains("Read the WAT source with read_wat before editing."));
    let results = replies(f, before)?;
    assert_eq!(results.len(), 2, "{results:?}");
    assert!(results[0].contains(&hash));
    Ok((session, results[1].clone()))
}

fn outside(f: &Fixture, role: &str, source: &str) -> Result<()> {
    // Temporary roots can be implicitly admitted. Use a separate project in
    // the ignored build tree so the host itself must reject both operations.
    let scratch = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("target/test-scratch");
    fs::create_dir_all(&scratch)?;
    let project = tempfile::tempdir_in(scratch)?;
    let file = project.path().join("math.wat");
    let other = format!(";; PRIVATE-PROJECT-593\n{source}");
    fs::write(&file, &other)?;
    f.mock.set_stream_router(|_| None);
    for (tool, args) in [
        ("read_wat", json!({"path":file})),
        (
            "checked_edit",
            json!({"path":file,"expected_sha256":format!("{:x}",Sha256::digest(&other)),
            "old":"i32.sub","new":"i32.add"}),
        ),
    ] {
        let before = f.mock.request_count();
        f.mock.first_tool_call(tool, args);
        f.turn_in(role, "Check another project's file", f.sandbox.workspace())?;
        let results = replies(f, before)?;
        assert_eq!(results.len(), 1, "{results:?}");
        assert!(
            results[0].contains("outside this session's admitted workspace"),
            "{results:?}"
        );
        assert!(!results[0].contains("PRIVATE-PROJECT-593"));
        assert_eq!(fs::read_to_string(&file)?, other);
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires NUO_TEST_CODING_EXT staged from nuo-lib/examples/coding"]
async fn installed_coder_tests_rolls_back_and_respects_workspace() -> Result<()> {
    let _serial = crate::support::serial();
    let f = Fixture::empty()?;
    let path = f.sandbox.workspace().join("math.wat");
    let package = std::path::PathBuf::from(std::env::var("NUO_TEST_CODING_EXT")?);
    let source = fs::read_to_string(package.join("math.wat"))?;
    fs::write(&path, &source)?;
    f.sandbox.write_file(
        &f.sandbox.config_dir().join("agent.toml"),
        r#"
[[permissions.allow]]
tool = "read_wat"
scope = "math.wat"
[[permissions.allow]]
tool = "checked_edit"
scope = "math.wat"
"#,
    )?;
    let daemon = f.start()?;
    let (role, _) = install(
        &f,
        "NUO_TEST_CODING_EXT",
        "checked-coding",
        "coder",
        Some("wat-editor"),
    )?;
    crate::stop(daemon);
    let _server = f.start()?;

    let (failed, result) = edit(&f, &role, "i32.mul")?;
    assert!(
        result.contains("add tests failed, original restored."),
        "{result}"
    );
    assert!(
        result.contains("add(2, 3) returned 6, expected 5"),
        "{result}"
    );
    assert_eq!(fs::read_to_string(&path)?, source);
    undo::check(&f.sandbox, &failed, undo::Expected::AlreadyRestored).await?;
    assert_eq!(fs::read_to_string(&path)?, source);

    let fixed = source.replace("i32.sub", "i32.add");
    let hash = format!("{:x}", Sha256::digest(&fixed));
    for conflict in [false, true] {
        let (session, result) = edit(&f, &role, "i32.add")?;
        assert!(
            result.contains("add tests passed, edit applied.") && result.contains(&hash),
            "{result}"
        );
        assert_eq!(fs::read_to_string(&path)?, fixed);
        let later = format!("{fixed};; newer user change\n");
        if conflict {
            fs::write(&path, &later)?;
        }
        let expected = if conflict {
            undo::Expected::Conflict
        } else {
            undo::Expected::Restore
        };
        undo::check(&f.sandbox, &session, expected).await?;
        assert_eq!(
            &fs::read_to_string(&path)?,
            if conflict { &later } else { &source }
        );
    }
    outside(&f, &role, &source)
}
