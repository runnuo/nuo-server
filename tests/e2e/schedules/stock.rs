//! Exercises both production executors with a real native tool and WASM guest.
//! Model replies are mocked. Fixtures come from the shared SDK examples.
use super::{streamed, wait_success};
use crate::{
    server_binary, start, stop,
    support::{Cli, MockProvider, Result, Sandbox, binary_path},
};
use serde_json::{Value, json};

#[test]
#[ignore = "requires NUO_TEST_STOCK_EXT staged from nuo-lib/examples/stock"]
fn delegated_stock_tool_transfers_json_in_both_executors() -> Result<()> {
    let _serial = crate::support::serial();
    let sandbox = Sandbox::new()?;
    let bin = binary_path()?;
    let mock = MockProvider::with_response("audit complete")?;
    sandbox.configure_openai_mock("mock-provider", "mock", "mock-1", &mock.base_url())?;
    let extension = std::env::var("NUO_TEST_STOCK_EXT")?;
    let host = server_binary();
    let plugin = |args: &[&str]| -> Result<Vec<u8>> {
        Ok(Cli::new(&host, &sandbox)
            .arg("plugin")
            .args(args.iter().copied())
            .success()?
            .stdout)
    };
    let daemon = start(&sandbox, &bin)?;
    let checked: Value = serde_json::from_slice(&plugin(&["check", &extension])?)?;
    let revision = checked["digest"].as_str().ok_or("missing digest")?;
    plugin(&["install", &extension])?;
    for (kind, id) in [
        ("tools", "stock-reader"),
        ("agents", "storekeeper"),
        ("agents", "auditor"),
        ("workflows", "stock-audit"),
    ] {
        plugin(&["activate", revision, kind, id])?;
    }
    let inventory: nuo_protocol::PluginInventory =
        serde_json::from_slice(&plugin(&["list", "--json"])?)?;
    let staged = inventory
        .extensions
        .iter()
        .find(|r| r.digest == revision)
        .ok_or("missing staged revision")?;
    let review = staged.contract.delegation_details("agents/auditor");
    assert!(
        review
            .iter()
            .any(|line| line.contains("lookup_stock") && line.contains("stock-reader")),
        "{review:?}"
    );
    let member = |id: &str| {
        inventory
            .entries
            .iter()
            .find(|e| {
                e.origin
                    .as_ref()
                    .is_some_and(|o| o.revision == revision && o.member == id)
            })
            .map(|e| e.id.as_str())
            .ok_or("missing activated member")
    };
    let auditor = member("auditor")?;
    let parent = member("storekeeper")?;
    let reader = member("stock-reader")?;
    for (kind, id) in [("tool", reader), ("agent", auditor), ("agent", parent)] {
        plugin(&["approve", kind, id])?;
    }
    let digest = &inventory.bundles.first().ok_or("missing workflow")?.digest;
    stop(daemon);

    let config = sandbox.config_dir().join("server.toml");
    let grants = format!(
        r#"[collaboration]
spawn = ["{auditor}"]
workflows = ["stock-audit"]
"#
    );
    let grant = format!(r#"delegated_tools = ["{auditor}/{reader}/lookup_stock"]"#);
    let run = |expected: &str, resume: bool| -> Result<String> {
        mock.first_tool_call(
            "run_workflow",
            json!({"workflow":"stock-audit","objective":"Check inventory"}),
        );
        let mut cmd = Cli::new(&bin, &sandbox).args([
            "--headless",
            "--role",
            parent,
            "-p",
            "Audit A1",
            "--json",
        ]);
        if resume {
            cmd = cmd.arg("--resume");
        }
        let out = cmd.success()?;
        let calls = streamed(&mock);
        let messages = calls.last().ok_or("no parent response")?["messages"]
            .as_array()
            .ok_or("no messages")?;
        let last = messages
            .iter()
            .rev()
            .find(|msg| msg["role"] == "tool")
            .ok_or("missing workflow result")?;
        assert!(
            last["content"]
                .as_str()
                .is_some_and(|s| s.contains(expected)),
            "{last}"
        );
        String::from_utf8(out.stdout)?
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .find(|ev| ev["type"] == "session_init")
            .and_then(|ev| ev["session_id"].as_str().map(str::to_owned))
            .ok_or_else(|| "missing durable session".into())
    };
    sandbox.write_file(&config, format!("{grants}{grant}\n"))?;
    let daemon = start(&sandbox, &bin)?;
    let session = run("A1 has 17 units available", false)?;
    // A model-driven child must see the same effective custom tool as the
    // deterministic workflow. Its transcript gets the producer's display text.
    let spawn_child = |granted: bool| -> Result<()> {
        let offset = streamed(&mock).len();
        mock.first_tool_call(
            "spawn_agent",
            json!({"description":"audit inventory","role":auditor,"prompt":"Check A1 in the catalog"}),
        );
        if granted {
            mock.queue_tool_call("lookup_stock", json!({"sku":"A1"}));
        }
        Cli::new(&bin, &sandbox)
            .args([
                "--headless",
                "--role",
                parent,
                "--resume",
                "-p",
                "Ask the auditor",
                "--json",
            ])
            .success()?;
        let calls = streamed(&mock);
        let child = calls.get(offset + 1).ok_or("missing child request")?;
        assert!(
            child["messages"]
                .to_string()
                .contains("Check A1 in the catalog")
        );
        let visible = child["tools"].to_string();
        assert!(!visible.contains("spawn_agent"));
        assert_eq!(visible.contains("lookup_stock"), granted, "{visible}");
        if granted {
            let result = calls.get(offset + 2).ok_or("missing child result")?;
            assert!(result["messages"].to_string().contains("Stock checked"));
        }
        Ok(())
    };
    spawn_child(true)?;
    stop(daemon);
    let before = streamed(&mock).len();
    let schedule = format!(
        r#"{grants}{grant}
[[schedules]]
id = "stock"
session = "{session}"
role = "{auditor}"
prompt = "Audit A1"
every_secs = 60
max_runs = 1
[schedules.app]
id = "stock-audit"
sha256 = "{digest}"
state_version = 1
max_tasks = 1
"#
    );
    sandbox.write_file(&config, &schedule)?;
    let daemon = start(&sandbox, &bin)?;
    let row = wait_success(&sandbox, "stock", "finished", 1)?;
    assert_eq!(row["app"]["state"], json!({"units":17}), "{row}");
    assert_eq!(
        streamed(&mock).len(),
        before,
        "deterministic call spent an inference turn"
    );
    let inspect = || -> Result<String> {
        Ok(String::from_utf8(
            Cli::new(&bin, &sandbox)
                .args(["action", "--inspect", "stock"])
                .success()?
                .stdout,
        )?)
    };
    let details = inspect()?;
    assert!(
        details.contains("ABI 4") && details.contains("JSON up to 16 KiB"),
        "{details}"
    );
    assert!(
        !details.contains("Missing delegated tool grant"),
        "{details}"
    );

    // Keep the same admitted binary, role, workflow and parent permissions.
    // Removing only the owner grant must prevent access to its JSON.
    sandbox.write_file(&config, schedule.replace(&grant, ""))?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    loop {
        let report = inspect()?;
        if report.contains(&format!(
            "Missing delegated tool grant {auditor}/{reader}/lookup_stock"
        )) {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "stale readiness: {report}"
        );
        std::thread::sleep(std::time::Duration::from_millis(150));
    }
    assert_eq!(run("Stock lookup unavailable", true)?, session);
    spawn_child(false)?;
    stop(daemon);
    Ok(())
}
