//! Installed declarative chat provider, real owner IPC and a loopback SSE peer.
use crate::support::{self, ChildGuard, Cli, MockProvider, Result, Sandbox, mock::PendingResponse};
use nuo_protocol::{PluginAdmission, PluginInventory};
use serde_json::Value;
use std::{
    fs,
    io::{BufRead, BufReader},
    path::PathBuf,
    process::Stdio,
    sync::mpsc,
    time::Duration,
};

const WAIT: Duration = Duration::from_secs(10);
const ID: &str = "studio-chat";
const ANSWER: &str = "MINT-42";

struct Chat {
    sandbox: Sandbox,
    bin: PathBuf,
    mock: MockProvider,
}

impl Chat {
    fn install() -> Result<(Self, ChildGuard)> {
        let sandbox = Sandbox::new()?;
        let mock = MockProvider::with_response(ANSWER)?;
        let source = PathBuf::from(std::env::var("NUO_TEST_CONVERSATION_EXT")?);
        let manifest = fs::read_to_string(source.join("provider.toml"))?;
        let root = "http://127.0.0.1:18765/v1";
        assert_eq!(manifest.matches(root).count(), 1);
        sandbox.write_file(
            &sandbox.workspace().join(ID).join("provider.toml"),
            manifest.replace(root, &format!("{}/v1", mock.base_url())),
        )?;
        // The instance owns the connection. Do not create a fallback declaration
        // in model_providers.toml that could mask a missing or refused plugin.
        sandbox.write_file(
            &sandbox.state_dir().join("connections.toml"),
            "[[connections]]\nname='echo-demo'\nprovider='studio-chat'\n",
        )?;
        sandbox.write_file(
            &sandbox.state_dir().join("credentials.toml"),
            "[connections]\necho-demo='test-key'\n",
        )?;
        sandbox.write_file(
            &sandbox.config_dir().join("client.toml"),
            "[connection]\ndefault_connection='echo-demo'\ndefault_model='echo-1'\n",
        )?;
        let chat = Self {
            sandbox,
            bin: support::binary_path()?,
            mock,
        };
        let server = crate::start(&chat.sandbox, &chat.bin)?;
        chat.plugin(&["install", ID])?;
        assert_eq!(chat.admission()?, PluginAdmission::NotRequired);
        Ok((chat, server))
    }

    fn plugin(&self, args: &[&str]) -> Result<Vec<u8>> {
        Ok(Cli::new(&crate::server_binary(), &self.sandbox)
            .arg("plugin")
            .args(args.iter().copied())
            .arg("--json")
            .success()?
            .stdout)
    }

    fn admission(&self) -> Result<PluginAdmission> {
        let inventory: PluginInventory = serde_json::from_slice(&self.plugin(&["list"])?)?;
        Ok(inventory
            .entries
            .into_iter()
            .find(|row| row.id == ID)
            .ok_or("missing chat plugin")?
            .admission)
    }

    fn cli(&self) -> Cli<'_> {
        Cli::new(&self.bin, &self.sandbox).timeout(WAIT)
    }

    fn prompt(&self, text: &str, resume: bool) -> Cli<'_> {
        let cli = self.cli().args(["--headless", "--json", "-p", text]);
        if resume { cli.arg("--resume") } else { cli }
    }

    fn completed(&self, text: &str, resume: bool) -> Result<String> {
        let output = self.prompt(text, resume).success()?;
        let events = events(output.stdout)?;
        assert_eq!(deltas(&events), [ANSWER]);
        assert_eq!(events.last().unwrap()["type"], "round_completed");
        assert_eq!(events.last().unwrap()["response"], ANSWER);
        session(&events)
    }

    fn streams(&self) -> Vec<Value> {
        self.mock
            .requests()
            .iter()
            .filter_map(|request| {
                let body = request.json()?;
                if body["stream"] != true {
                    return None;
                }
                assert_eq!(request.path, "/v1/chat/completions");
                assert_eq!(request.headers["authorization"], "Bearer test-key");
                assert_eq!(body["model"], "echo-1");
                Some(body)
            })
            .collect()
    }

    fn history(&self, id: &str) -> Result<Value> {
        let rows: Vec<Value> = serde_json::from_slice(
            &self
                .cli()
                .args(["thread", "ls", "--json"])
                .success()?
                .stdout,
        )?;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["id"], id);
        assert_eq!(rows[0]["hosting"], "dormant");
        Ok(rows.into_iter().next().unwrap())
    }

    fn paused(&self) -> Result<(LiveTurn, PendingResponse)> {
        let upstream = self.mock.pause_after_delta("第一段 ");
        let mut child = self
            .sandbox
            .command(&self.bin)
            .args(["--headless", "--json", "-p", "Start a stream"])
            .stdout(Stdio::piped())
            .spawn()?;
        let stdout = child.stdout.take().ok_or("missing stdout")?;
        let mut turn = LiveTurn {
            child: ChildGuard::new(child),
            events: Vec::new(),
            lines: read_lines(stdout),
        };
        let pending = upstream.recv_timeout(WAIT)?;
        // No finish frame or second token has been sent. A buffered client
        // or a proxy that waits for the full reply will time out here.
        loop {
            let line = turn.lines.recv_timeout(WAIT)??;
            let event: Value = serde_json::from_str(&line)?;
            let first = event["type"] == "text_delta";
            turn.events.push(event);
            if first {
                break;
            }
        }
        assert_eq!(deltas(&turn.events), ["第一段 "]);
        assert!(turn.child.try_wait()?.is_none());
        session(&turn.events)?;
        Ok((turn, pending))
    }
}

fn events(bytes: Vec<u8>) -> Result<Vec<Value>> {
    Ok(String::from_utf8(bytes)?
        .lines()
        .map(serde_json::from_str)
        .collect::<serde_json::Result<_>>()?)
}

fn session(events: &[Value]) -> Result<String> {
    let init = events.first().ok_or("missing session_init")?;
    assert_eq!(init["type"], "session_init");
    assert_eq!(init["provider"], "echo-demo");
    assert_eq!(init["model"], "echo-1");
    Ok(init["session_id"]
        .as_str()
        .ok_or("missing session ID")?
        .to_owned())
}

fn deltas(events: &[Value]) -> Vec<&str> {
    events
        .iter()
        .filter(|e| e["type"] == "text_delta")
        .map(|e| e["delta"].as_str().unwrap())
        .collect()
}

type Lines = mpsc::Receiver<std::io::Result<String>>;

fn read_lines(stdout: std::process::ChildStdout) -> Lines {
    let (send, receive) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            if send.send(line).is_err() {
                break;
            }
        }
    });
    receive
}

struct LiveTurn {
    child: ChildGuard,
    events: Vec<Value>,
    lines: Lines,
}

impl LiveTurn {
    fn finish(mut self, success: bool) -> Result<Vec<Value>> {
        let status = support::eventually(WAIT, || self.child.try_wait().transpose())??;
        assert_eq!(status.success(), success, "{status}");
        for line in self.lines {
            self.events.push(serde_json::from_str(&line?)?);
        }
        Ok(self.events)
    }
}

#[test]
#[ignore = "requires NUO_TEST_CONVERSATION_EXT"]
fn installed_provider_streams_before_completion() -> Result<()> {
    let _serial = support::serial();
    let (chat, _server) = Chat::install()?;
    let (turn, pending) = chat.paused()?;
    pending.send()?;
    let events = turn.finish(true)?;
    assert_eq!(deltas(&events), ["第一段 ", ANSWER]);
    let done = events.last().unwrap();
    assert_eq!(done["type"], "round_completed");
    assert_eq!(done["response"], "第一段 MINT-42");
    assert_eq!(chat.streams().len(), 1);
    Ok(())
}

#[test]
#[ignore = "requires NUO_TEST_CONVERSATION_EXT"]
fn resumed_history_survives_restart_and_stays_in_its_thread() -> Result<()> {
    let _serial = support::serial();
    let (chat, server) = Chat::install()?;
    let id = chat.completed("remember ALPHA-17", false)?;
    assert_eq!(chat.completed("repeat BETA-29", true)?, id);
    let before = chat.history(&id)?;
    assert_eq!(before["message_count"], 4);
    crate::stop(server);
    let _restart = crate::start(&chat.sandbox, &chat.bin)?;
    let after = chat.history(&id)?;
    assert_eq!(after["message_count"], before["message_count"]);
    assert_eq!(chat.completed("after restart GAMMA-31", true)?, id);
    assert_ne!(chat.completed("new topic DELTA-43", false)?, id);
    let requests = chat.streams();
    assert_eq!(requests.len(), 4);
    let expected = [
        ("user", "ALPHA-17"),
        ("assistant", ANSWER),
        ("user", "BETA-29"),
        ("assistant", ANSWER),
        ("user", "GAMMA-31"),
    ];
    for (i, request) in requests[..3].iter().enumerate() {
        let history: Vec<_> = request["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|m| matches!(m["role"].as_str(), Some("user" | "assistant")))
            .collect();
        assert_eq!(history.len(), 2 * i + 1, "{history:?}");
        for (msg, (role, text)) in history.into_iter().zip(expected) {
            assert_eq!(msg["role"], role);
            assert!(msg["content"].to_string().contains(text), "{msg}");
        }
    }
    let fresh = requests[3]["messages"].to_string();
    assert!(fresh.contains("DELTA-43"));
    for (_, text) in expected {
        assert!(!fresh.contains(text));
    }
    Ok(())
}

#[test]
#[ignore = "requires NUO_TEST_CONVERSATION_EXT"]
fn interrupt_stops_upstream_and_allows_another_turn() -> Result<()> {
    let _serial = support::serial();
    let (chat, _server) = Chat::install()?;
    let (turn, pending) = chat.paused()?;
    let id = session(&turn.events)?;
    // SAFETY: a live owned child, never a PID taken from a discovery file.
    assert_eq!(
        unsafe { libc::kill(turn.child.id() as libc::pid_t, libc::SIGINT) },
        0
    );
    let events = turn.finish(false)?;
    assert_eq!(events.last().unwrap()["type"], "round_interrupted");
    assert_eq!(events.last().unwrap()["reason"], "user");
    assert_eq!(events.last().unwrap()["reason_label"], "Ctrl+C");
    assert!(!events.iter().any(|e| e["type"] == "round_completed"));
    pending.wait_for_close()?;
    chat.history(&id)?;
    assert_eq!(chat.completed("retry after cancel", true)?, id);
    let requests = chat.streams();
    assert_eq!(requests.len(), 2);
    assert!(!requests[1]["messages"].to_string().contains("第一段"));
    Ok(())
}

#[test]
#[ignore = "requires NUO_TEST_CONVERSATION_EXT"]
fn revocation_blocks_resumed_and_new_requests_until_approved() -> Result<()> {
    let _serial = support::serial();
    let (chat, server) = Chat::install()?;
    let id = chat.completed("before revoke", false)?;
    let deny = |resume| -> Result<()> {
        let output = chat.prompt("private after revoke", resume).output()?;
        assert!(!output.status.success());
        let events = events(output.stdout)?;
        if resume {
            assert_eq!(session(&events)?, id);
        }
        let end = events.last().unwrap();
        assert_eq!(end["type"], "error");
        assert!(
            end["error"]
                .as_str()
                .unwrap()
                .contains("provider plugin revoked"),
            "{end}"
        );
        assert!(deltas(&events).is_empty());
        assert!(!events.iter().any(|e| e["type"] == "retry_scheduled"));
        assert_eq!(chat.streams().len(), 1);
        assert!(
            !chat
                .mock
                .requests()
                .iter()
                .any(|r| r.body.contains("private after revoke"))
        );
        Ok(())
    };
    chat.plugin(&["revoke", "provider", ID])?;
    assert_eq!(chat.admission()?, PluginAdmission::Revoked);
    deny(true)?;
    crate::stop(server);
    let _restart = crate::start(&chat.sandbox, &chat.bin)?;
    assert_eq!(chat.admission()?, PluginAdmission::Revoked);
    deny(false)?;
    chat.plugin(&["approve", "provider", ID])?;
    assert_eq!(chat.admission()?, PluginAdmission::NotRequired);
    chat.completed("approval restored", false)?;
    assert_eq!(chat.streams().len(), 2);
    Ok(())
}

#[tokio::test]
#[ignore = "requires NUO_TEST_CONVERSATION_EXT"]
async fn already_attached_chat_rechecks_authority_before_sending() -> Result<()> {
    use crate::support::ws::{connect_ws, next_json};
    use futures::SinkExt;
    use nuo_protocol::{
        AgentRequest, AgentResponse, RoundEvent, ThreadPhase, ThreadTarget, wire::Wire,
    };
    use tokio_tungstenite::tungstenite::Message;

    let _serial = support::serial();
    let (chat, server) = Chat::install()?;
    let mut ws = connect_ws(&chat.sandbox).await?;
    let frame = |wire: Wire| Message::Text(serde_json::to_string(&wire).unwrap().into());
    ws.send(frame(Wire::Subscribe {
        request_id: 1,
        target: ThreadTarget::New { options: None },
        project: Some(chat.sandbox.workspace().to_owned()),
    }))
    .await?;
    let Wire::Subscribed { thread_id, .. } = serde_json::from_value(next_json(&mut ws).await?)?
    else {
        return Err("missing subscription".into());
    };
    let mut ready = false;
    let mut selected = false;
    loop {
        let Wire::Response {
            thread_id: id,
            response,
            ..
        } = serde_json::from_value(next_json(&mut ws).await?)?
        else {
            return Err("unexpected chat frame".into());
        };
        assert_eq!(id, thread_id);
        match response {
            AgentResponse::ThreadSnapshot(snapshot) => {
                selected = snapshot.provider == "echo-demo" && snapshot.model == "echo-1";
            }
            AgentResponse::ThreadPhase(update)
                if !ready && matches!(update.phase, ThreadPhase::Ready) =>
            {
                assert!(selected);
                // The resident driver already holds a provider and a credential source.
                chat.plugin(&["revoke", "provider", ID])?;
                ws.send(frame(Wire::Request {
                    thread_id: thread_id.clone(),
                    request: AgentRequest::Prompt {
                        text: "must stay local".into(),
                        images: vec![],
                        sent_at_ms: None,
                    },
                }))
                .await?;
                ready = true;
            }
            AgentResponse::Round { scope, .. } if ready => match scope.into_event() {
                RoundEvent::Error(message) => {
                    assert!(message.contains("provider plugin revoked"), "{message}");
                    break;
                }
                RoundEvent::StreamDelta(_)
                | RoundEvent::Text(_)
                | RoundEvent::RoundCompleted(_)
                | RoundEvent::RetryScheduled { .. } => return Err("revoked chat continued".into()),
                _ => {}
            },
            AgentResponse::Error(err) => return Err(err.into()),
            _ => {}
        }
    }
    crate::stop(server);
    assert_eq!(chat.mock.request_count(), 0);
    Ok(())
}
