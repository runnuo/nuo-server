//! Verify the owner and role boundaries at the public IPC and model endpoints.
use crate::support::{self, Cli, MockProvider, Result, Sandbox};
use serde_json::{Value, json};
use std::{fs, path::PathBuf, time::Duration};

pub(super) struct Fixture {
    pub sandbox: Sandbox,
    pub bin: PathBuf,
    pub mock: MockProvider,
}

impl Fixture {
    pub fn empty() -> Result<Self> {
        let sandbox = Sandbox::new()?;
        let mock = MockProvider::with_response("acknowledged")?;
        sandbox.configure_openai_mock("mock-provider", "mock", "mock-1", &mock.base_url())?;
        Ok(Self {
            sandbox,
            mock,
            bin: support::binary_path()?,
        })
    }
    pub fn new(policy: &str) -> Result<Self> {
        let fixture = Self::empty()?;
        let sandbox = &fixture.sandbox;
        for id in ["analyst", "observer", "blocked"] {
            let deny = if id == "blocked" { "['*']" } else { "[]" };
            sandbox.write_file(
                &sandbox.config_dir().join(format!("roles/{id}/role.toml")),
                format!(
                    r#"
schema_version = 5
id = "{id}"
name = "{id}"
version = "0.0.1"
instructions = "Use only permitted evidence."
workspace = "bound"
[capabilities]
tools = []
[permissions]
deny = {deny}
{policy}
"#
                ),
            )?;
        }
        Ok(fixture)
    }
    pub fn start(&self) -> Result<support::ChildGuard> {
        super::start(&self.sandbox, &self.bin)
    }
    pub fn cli(&self) -> Cli<'_> {
        Cli::new(&self.bin, &self.sandbox).timeout(Duration::from_secs(90))
    }
    pub fn data(&self, args: &[&str]) -> Result<Value> {
        let reply = self.cli().arg("data").args(args).success()?;
        Ok(serde_json::from_slice(&reply.stdout)?)
    }
    pub fn request(&self, kind: &str, request: Value) -> Result<Value> {
        self.sandbox.write_file(
            &self.sandbox.workspace().join("request.json"),
            json!({"kind":kind,"request":request}).to_string(),
        )?;
        self.data(&["request", "request.json"])
    }
    pub fn turn(&self, role: &str, query: &str) -> Result<(String, String)> {
        self.run_turn(self.cli(), role, query)
    }
    pub fn turn_in(
        &self,
        role: &str,
        query: &str,
        project: &std::path::Path,
    ) -> Result<(String, String)> {
        self.run_turn(self.cli().arg("--project").arg(project), role, query)
    }
    fn run_turn(&self, cli: Cli<'_>, role: &str, query: &str) -> Result<(String, String)> {
        let previous = self.mock.request_count();
        let output = cli
            .args(["--headless", "--role", role, "-p", query, "--json"])
            .success()?;
        let session = String::from_utf8(output.stdout)?
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .find(|event| event["type"] == "session_init")
            .and_then(|event| event["session_id"].as_str().map(str::to_owned))
            .ok_or("missing session")?;
        let body = self
            .mock
            .requests()
            .iter()
            .skip(previous)
            .filter_map(|r| r.json())
            .find(|b| b["stream"] == true && b["messages"].to_string().contains(query))
            .ok_or("missing inference")?;
        let messages = body["messages"]
            .as_array()
            .ok_or("messages")?
            .iter()
            .filter_map(|m| m["content"].as_str())
            .collect::<Vec<_>>()
            .join("\n");
        Ok((session, messages))
    }
}

const POLICY: &str = r#"
[retrieval]
auto = true
producers = ["knowledge:manual","artifacts"]
max_latency_ms = 5000
budget_tokens = 1024
"#;

#[test]
fn citations_follow_live_grants_and_deletion() -> Result<()> {
    let _serial = support::serial();
    let f = Fixture::new(POLICY)?;
    let _server = f.start()?;
    let doc = f.request(
        "documents",
        json!({"action":"put","scope":"manual","document":{
            "id":"refund","source":"policies/refund.md","text":"退款校验标记 ALPHA-716"
        }}),
    )?;
    let ask = |role| f.turn(role, "退款校验").map(|(_, s)| s);
    assert!(
        f.data(&["search", "manual", "退款校验"])?
            .to_string()
            .contains("ALPHA-716")
    );
    assert!(!ask("analyst")?.contains("ALPHA-716"));
    let share = |readers: Value| {
        f.request(
            "documents",
            json!({"action":"set_readers","scope":"manual","id":"refund","readers":readers}),
        )
    };
    let readers = json!([{"role":"analyst"},{"role":"blocked"}]);
    share(readers.clone())?;
    let allowed = ask("analyst")?;
    assert!(allowed.contains("ALPHA-716") && allowed.contains("knowledge:manual"));
    assert!(allowed.contains(&format!("refund@{}#1", doc["revision"].as_str().unwrap())));
    assert!(allowed.contains("policies/refund.md"));
    assert!(!ask("observer")?.contains("ALPHA-716"));
    assert!(!ask("blocked")?.contains("ALPHA-716"));
    share(json!([]))?;
    assert!(!ask("analyst")?.contains("ALPHA-716"));
    share(readers)?;
    f.request(
        "documents",
        json!({"action":"delete","scope":"manual","id":"refund"}),
    )?;
    assert!(!ask("analyst")?.contains("ALPHA-716"));
    Ok(())
}

#[test]
fn large_dataset_round_trip_and_authorized_summary() -> Result<()> {
    use sha2::{Digest, Sha256};
    let _serial = support::serial();
    let f = Fixture::new(POLICY)?;
    let _server = f.start()?;
    let numbers = "123456789\n".repeat(450_000) + "-9";
    f.sandbox
        .write_file(&f.sandbox.workspace().join("numbers"), &numbers)?;
    let artifact = f.data(&["upload", "numbers", "text/plain", "300"])?;
    let digest = format!("{:x}", Sha256::digest(numbers.as_bytes()));
    assert_eq!(artifact["sha256"], digest);
    let id = artifact["id"].as_str().unwrap();
    let stats = f.data(&["analyze", id])?;
    assert_eq!(stats["lines"], 450001);
    assert_eq!(
        stats["integer_column"],
        json!({"min":-9,"max":123456789,"sum":"55555555049991"})
    );
    f.data(&["download", id, "download"])?;
    assert_eq!(
        fs::read_to_string(f.sandbox.workspace().join("download"))?,
        numbers
    );
    assert!(
        !f.cli()
            .args(["data", "download", id, "numbers"])
            .output()?
            .status
            .success()
    );
    let ask = || {
        f.turn("analyst", &format!("summarize artifact:{id}"))
            .map(|(_, s)| s)
    };
    assert!(!ask()?.contains(&digest));
    let change = |action| {
        f.request(
            "artifact",
            json!({"action":action,"id":id,"reader":{"role":"analyst"}}),
        )
    };
    change("grant")?;
    let body = ask()?;
    assert!(body.contains(&digest) && body.contains("55555555049991"));
    assert!(!body.contains("123456789\n123456789"));
    let evidence = body
        .split_once("Retrieved evidence")
        .ok_or("missing evidence")?
        .1;
    let excerpt = evidence.lines().take(2).collect::<Vec<_>>().join("\n");
    assert!(nuo_protocol::tokenizer::count_tokens(&format!("Retrieved evidence{excerpt}")) <= 1024);
    change("revoke")?;
    assert!(!ask()?.contains(&digest));
    change("grant")?;
    f.request("artifact", json!({"action":"delete","id":id}))?;
    assert!(!ask()?.contains(&digest));
    assert_eq!(f.data(&["artifacts"])?, json!([]));
    Ok(())
}

#[tokio::test]
async fn authenticated_websocket_cannot_manage_data() -> Result<()> {
    use futures::SinkExt;
    use support::ws::{connect_ws, next_json};
    use tokio_tungstenite::tungstenite::Message;
    let _serial = support::serial();
    let f = Fixture::new(POLICY)?;
    let _server = f.start()?;
    let mut ws = connect_ws(&f.sandbox).await?;
    let request = nuo_protocol::ControlRequest::ManageKnowledge {
        request: Box::new(nuo_protocol::knowledge::Request::Artifact(
            nuo_protocol::knowledge::ArtifactRequest::List {},
        )),
    };
    ws.send(Message::Text(
        json!({"type":"Control","request_id":37,"request":request})
            .to_string()
            .into(),
    ))
    .await?;
    loop {
        let reply = next_json(&mut ws).await?;
        if reply["type"] == "ControlReply" && reply["request_id"] == 37 {
            assert_eq!(reply["ok"], false);
            assert_eq!(reply["code"], "owner_ipc_required");
            assert!(reply["payload"].is_null());
            return Ok(());
        }
    }
}
