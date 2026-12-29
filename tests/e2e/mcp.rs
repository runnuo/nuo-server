//! Exercise a separately configured stdio server from an installed guide.
use crate::{
    data_plugins::install,
    knowledge::Fixture,
    support::{
        Result,
        ws::{WsStream, connect_ws, next_json},
    },
};
use futures::SinkExt;
use nuo_protocol::{
    AgentRequest, AgentResponse, McpConnectionFailure, McpServerState, RoundEvent,
    ThreadContextSnapshot, ThreadInitOptions, ThreadPhase, ThreadTarget, TrustDecision,
    TrustDomain, wire::Wire,
};
use serde_json::{Value, json};
use std::{path::PathBuf, time::Duration};
use tokio_tungstenite::tungstenite::Message;

async fn send(ws: &mut WsStream, frame: Wire) -> Result<()> {
    ws.send(Message::Text(serde_json::to_string(&frame)?.into()))
        .await?;
    Ok(())
}

struct Guide<'a> {
    f: &'a Fixture,
    ws: WsStream,
    id: String,
}

impl<'a> Guide<'a> {
    async fn open(f: &'a Fixture, role: String) -> Result<Self> {
        let mut ws = connect_ws(&f.sandbox).await?;
        send(
            &mut ws,
            Wire::Subscribe {
                request_id: 1,
                target: ThreadTarget::New {
                    options: Some(ThreadInitOptions::default().with_role(Some(role))),
                },
                project: Some(f.sandbox.workspace().to_owned()),
            },
        )
        .await?;
        let id = match serde_json::from_value::<Wire>(next_json(&mut ws).await?)? {
            Wire::Subscribed { thread_id, .. } => thread_id,
            other => return Err(format!("cannot open guide: {other:?}").into()),
        };
        let mut guide = Self { f, ws, id };
        loop {
            if let AgentResponse::ThreadPhase(update) = guide.response().await? {
                match update.phase {
                    ThreadPhase::Ready => return Ok(guide),
                    ThreadPhase::Failed { message, .. } => return Err(message.into()),
                    ThreadPhase::Preparing { .. } => {}
                }
            }
        }
    }

    async fn request(&mut self, request: AgentRequest) -> Result<()> {
        send(
            &mut self.ws,
            Wire::Request {
                thread_id: self.id.clone(),
                request,
            },
        )
        .await
    }

    async fn response(&mut self) -> Result<AgentResponse> {
        match serde_json::from_value::<Wire>(next_json(&mut self.ws).await?)? {
            Wire::Response {
                response: AgentResponse::Error(message),
                ..
            }
            | Wire::Error { message, .. } => Err(message.into()),
            Wire::Response {
                thread_id,
                response,
                ..
            } if thread_id == self.id => Ok(response),
            other => Err(format!("unexpected guide frame: {other:?}").into()),
        }
    }

    async fn context(&mut self, request: AgentRequest) -> Result<ThreadContextSnapshot> {
        self.request(request).await?;
        loop {
            if let AgentResponse::ThreadContext(snapshot) = self.response().await? {
                return Ok(snapshot);
            }
        }
    }

    async fn trust(&mut self, decision: TrustDecision) -> Result<ThreadContextSnapshot> {
        self.request(AgentRequest::SetWorkspaceTrust {
            domain: TrustDomain::UserAssets,
            decision,
        })
        .await?;
        loop {
            if let AgentResponse::Round { scope, .. } = self.response().await?
                && let RoundEvent::HarnessState(status) = scope.into_event()
            {
                let assets = status.workspace_security.user_assets;
                if match decision {
                    TrustDecision::Grant => assets.is_trusted(),
                    TrustDecision::Deny => assets.is_denied(),
                } {
                    break;
                }
            }
        }
        self.context(AgentRequest::ReconnectMcpServer {
            name: "handbook".into(),
        })
        .await
    }

    /// Only the selected live thread changes. A tool mask must outlive its
    /// server's connection so a reconnect cannot undo the user's decision.
    async fn check_session_controls(&mut self, peer: &mut Guide<'_>) -> Result<()> {
        let server = |enabled| AgentRequest::ToggleMcpServer {
            name: "handbook".into(),
            enabled,
        };
        let toggle = |enabled| AgentRequest::ToggleTool {
            name: "mcp__handbook__lookup".into(),
            enabled,
        };
        let check_lookup = |ctx: ThreadContextSnapshot, enabled: bool| {
            let service = &ctx.mcp[0];
            assert_eq!(service.state, McpServerState::Connected);
            let tool = ctx
                .tools
                .iter()
                .find(|item| item.name == "mcp__handbook__lookup")
                .unwrap();
            assert!(service.tool_names.contains(&tool.name));
            assert_eq!(tool.source, "mcp:handbook");
            assert_eq!(tool.enabled, enabled);
            assert_eq!(tool.risk.as_deref(), Some("read_only"));
            assert!(tool.parameters.is_some());
            assert!(
                !service
                    .tool_names
                    .iter()
                    .any(|name| name.ends_with("__archive"))
            );
        };
        check_lookup(self.context(toggle(false)).await?, false);
        for request in [
            server(false),
            AgentRequest::ReconnectMcpServer {
                name: "handbook".into(),
            },
        ] {
            let ctx = self.context(request).await?;
            assert_eq!(ctx.mcp[0].state, McpServerState::Disabled);
            assert!(ctx.mcp[0].tool_names.is_empty());
            assert!(!ctx.tools.iter().any(|tool| tool.source == "mcp:handbook"));
        }
        check_lookup(
            peer.context(AgentRequest::ReconnectMcpServer {
                name: "handbook".into(),
            })
            .await?,
            true,
        );
        check_lookup(self.context(server(true)).await?, false);
        check_lookup(self.context(toggle(true)).await?, true);
        Ok(())
    }

    // A single call per prompt lets us inspect the new response independently
    // of tool results that are still visible in earlier conversation history.
    async fn call(&mut self, name: &str, args: Value, denied: bool) -> Result<String> {
        let before = self.f.mock.request_count();
        let public = format!("mcp__handbook__{name}");
        self.f.mock.first_tool_call(&public, args);
        self.request(AgentRequest::Prompt {
            text: format!("Consult the handbook using {name} (request {before})"),
            images: vec![],
            sent_at_ms: None,
        })
        .await?;
        let mut completed = false;
        let mut failed = None;
        loop {
            if let AgentResponse::Round { scope, .. } = self.response().await? {
                match scope.into_event() {
                    RoundEvent::ToolResult {
                        name, structured, ..
                    } => {
                        assert_eq!(name, public);
                        failed = Some(structured.is_error());
                    }
                    RoundEvent::RoundCompleted(_) => completed = true,
                    RoundEvent::HarnessState(s) if completed && s.loop_status.is_idle() => break,
                    RoundEvent::Error(message) => return Err(message.into()),
                    RoundEvent::PermissionRequest(p) => {
                        return Err(format!("unexpected permission for {}", p.tool).into());
                    }
                    _ => {}
                }
            }
        }
        let requests = self.f.mock.requests();
        let mut streams = requests
            .iter()
            .skip(before)
            .filter_map(|r| r.json())
            .filter(|r| r["stream"] == true);
        let first = streams.next().ok_or("missing guide prompt")?;
        assert!(
            first["messages"]
                .to_string()
                .contains("Cite the handbook resource URI and prompt name.")
        );
        let tools = first["tools"].as_array().ok_or("missing tool schemas")?;
        assert!(
            tools.iter().any(|t| t["function"]["name"] == public),
            "{tools:?}"
        );
        assert!(
            !tools
                .iter()
                .any(|t| t["function"]["name"] == "mcp__handbook__archive")
        );
        let last = streams.next_back().ok_or("missing model follow-up")?;
        let messages = last["messages"].as_array().ok_or("missing messages")?;
        let reply = messages
            .iter()
            .rev()
            .take_while(|m| m["role"] != "user")
            .find(|m| m["role"] == "tool")
            .ok_or("missing current tool result")?;
        let content = reply["content"].as_str().ok_or("missing tool text")?;
        assert_eq!(failed, Some(denied), "{name}: {content}");
        if !denied {
            assert!(
                content.contains("<untrusted origin=\"mcp\"") && content.contains("</untrusted>"),
                "{content}"
            );
        }
        Ok(content.to_owned())
    }

    async fn check_edition(&mut self, edition: &str) -> Result<()> {
        let resources = self.call("list_resources", json!({}), false).await?;
        let prompts = self.call("list_prompts", json!({}), false).await?;
        let uri = format!("handbook://travel/{edition}");
        let prompt = format!("brief_{edition}");
        assert!(resources.contains(&uri), "{resources}");
        assert!(
            prompts.contains(&prompt) && prompts.contains("team"),
            "{prompts}"
        );
        for hidden in ["private", "internal"] {
            assert!(!resources.contains(hidden) && !prompts.contains(hidden));
        }
        let read = self
            .call("read_resource", json!({"uri":uri}), false)
            .await?;
        assert!(read.contains(&format!("TRAVEL-411 {edition}")), "{read}");
        let brief = self
            .call(
                "get_prompt",
                json!({"name":prompt,"arguments":{"team":"Orchid"}}),
                false,
            )
            .await?;
        assert!(
            brief.contains(&format!("BRIEF-517 {edition} for Orchid")),
            "{brief}"
        );
        Ok(())
    }
}

#[tokio::test]
#[ignore = "requires NUO_TEST_MCP_EXT staged from nuo-lib/examples/mcp"]
async fn installed_guide_observes_scoped_resources_and_prompts() -> Result<()> {
    let _serial = crate::support::serial();
    let f = Fixture::empty()?;
    let package = PathBuf::from(std::env::var("NUO_TEST_MCP_EXT")?);
    let script = serde_json::to_string(&package.join("server.py").canonicalize()?)?;
    // Only this isolated instance declares the server. Installing a role
    // cannot authorize an MCP connection or start the script.
    f.sandbox.write_file(
        &f.sandbox.config_dir().join("agent.toml"),
        format!(
            r#"
[mcp.handbook]
command = ["python3", "-I", "-B", {script}]
read_only = true
defer_tools = false
enable_resources = true
enable_prompts = true
allow_tools = ["lookup", "archive", "list_resources", "read_resource", "list_prompts", "get_prompt"]
allow_resources = ["handbook://travel/v1", "handbook://travel/v2", "handbook://travel/private"]
deny_resources = ["handbook://travel/private"]
allow_prompts = ["brief_v1", "brief_v2", "brief_private"]
deny_prompts = ["brief_private"]
"#
        ),
    )?;
    let daemon = f.start()?;
    let (role, _) = install(&f, "NUO_TEST_MCP_EXT", "mcp-handbook", "guide", None)?;
    crate::stop(daemon);
    let _server = f.start()?;
    let mut guide = Guide::open(&f, role.clone()).await?;
    let reconnect = AgentRequest::ReconnectMcpServer {
        name: "handbook".into(),
    };
    let before = guide.context(reconnect).await?;
    assert_eq!(
        before.mcp[0].state,
        McpServerState::Failed(McpConnectionFailure::TrustRequired)
    );
    assert!(before.mcp[0].tool_names.is_empty());
    let trusted = guide.trust(TrustDecision::Grant).await?;
    assert_eq!(trusted.mcp[0].state, McpServerState::Connected);
    let lookup = |context: &ThreadContextSnapshot, edition: &str| {
        context
            .tools
            .iter()
            .any(|t| t.name == "mcp__handbook__lookup" && t.description.contains(edition))
    };
    assert!(lookup(&trusted, "v1"));
    guide
        .check_session_controls(&mut Guide::open(&f, role).await?)
        .await?;
    guide.check_edition("v1").await?;
    for hidden in ["private", "internal"] {
        let uri = format!("handbook://travel/{hidden}");
        let name = format!("brief_{hidden}");
        let read = guide
            .call("read_resource", json!({"uri":uri}), true)
            .await?;
        let brief = guide
            .call(
                "get_prompt",
                json!({"name":name,"arguments":{"team":"Orchid"}}),
                true,
            )
            .await?;
        assert!(!read.contains("TRAVEL-411") && !brief.contains("BRIEF-517"));
    }
    // The server counts any restricted reads it receives. Local rejection
    // must happen before forwarding, even for items in both allow and deny.
    let index = guide.call("lookup", json!({}), false).await?;
    assert!(
        index.contains("LOOKUP-722 v2 restricted_calls=0"),
        "{index}"
    );
    // Only a new tools/list after the two list_changed notifications can
    // update this description. QueryThreadContext never triggers discovery.
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if lookup(
                &guide.context(AgentRequest::QueryThreadContext).await?,
                "v2",
            ) {
                return Ok::<_, Box<dyn std::error::Error + Send + Sync>>(());
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await??;
    guide.check_edition("v2").await?;
    let denied = guide.trust(TrustDecision::Deny).await?;
    assert_eq!(
        denied.mcp[0].state,
        McpServerState::Failed(McpConnectionFailure::TrustRequired)
    );
    assert!(denied.mcp[0].tool_names.is_empty());
    Ok(())
}
