use super::*;
use async_trait::async_trait;
use nuo_persistence::config::Config;
use nuo_protocol::{Provider, ProviderCompletion, ProviderError, TransportTelemetry};
use nuo_tool_sdk::{Tool, ToolContext};
use serde_json::json;

struct PeerProvider {
    calls: mpsc::UnboundedSender<ModelRequest>,
}

#[async_trait]
impl Provider for PeerProvider {
    async fn chat(&self, request: &ModelRequest) -> Result<ProviderCompletion, ProviderError> {
        self.calls.send(request.clone()).unwrap();
        if request.messages[0].content == "wait" {
            std::future::pending::<()>().await;
        }
        Ok(ProviderCompletion::message(Message::new(
            Role::Assistant,
            "result",
        )))
    }

    async fn stream_chat(
        &self,
        _: &ModelRequest,
        _: TransportTelemetry,
    ) -> Result<futures::stream::BoxStream<'static, Result<String, ProviderError>>, ProviderError>
    {
        unreachable!("peer consultations are single, non-streaming requests")
    }
}

struct Member {
    agent: Arc<Agent>,
    addr: AgentAddress,
    handle: MailboxHandle,
    events: broadcast::Sender<AgentResponse>,
    calls: mpsc::UnboundedReceiver<ModelRequest>,
}

impl Member {
    async fn join(registry: &ThreadRegistry, id: &str, root: &std::path::Path) -> Self {
        let (tx, calls) = mpsc::unbounded_channel();
        let (events, _) = broadcast::channel(8);
        let agent = Arc::new(Agent::new(
            Arc::new(PeerProvider { calls: tx }),
            vec![],
            AgentIdentity::new(id, format!("Role of {id}")),
        ));
        agent.set_admit_mcp(vec![]);
        let handle = registry
            .register_session_mailbox(
                id,
                &events,
                &CancellationToken::new(),
                Some(SessionParticipant {
                    agent: &agent,
                    provider: Arc::new(std::sync::RwLock::new(agent.provider.clone())),
                    workspace: Some(root),
                }),
            )
            .await
            .unwrap();
        let addr = AgentAddress::session(id).unwrap();
        Self {
            agent,
            addr,
            handle,
            events,
            calls,
        }
    }

    fn tool(&self, name: &str) -> Option<Arc<dyn Tool>> {
        self.agent
            .installed_tools()
            .into_iter()
            .find(|t| t.name() == name)
    }
}

#[tokio::test]
async fn directed_peer_isolation_and_live_revocation() {
    let (_guard, workspace) = crate::test_support::sandboxed_paths();
    let registry = ThreadRegistry::prehost_only(crate::test_support::database());
    let a = Member::join(&registry, "a", workspace.path()).await;
    let mut b = Member::join(&registry, "b", workspace.path()).await;
    let other = tempfile::tempdir().unwrap();
    let outsider = Member::join(&registry, "c", other.path()).await;
    assert!(a.tool("delegate_to_peer").is_none());
    let mut config = Config::default();
    config.collaboration.links = vec![["a".into(), "b".into()], ["a".into(), "c".into()]];
    registry.install_config(config).await;
    let delegate = a.tool("delegate_to_peer").unwrap();
    assert!(a.tool("publish_to_channel").is_none());
    assert!(b.tool("delegate_to_peer").is_none());
    assert!(!registry.fabric.can_delegate(&a.addr, &outsider.addr).await);
    let task = json!({"peer":b.addr.as_str(),"task":"one question"}).to_string();
    let ctx = ToolContext::default();
    let result = tokio::time::timeout(Duration::from_secs(3), delegate.execute_text(&ctx, &task))
        .await
        .unwrap()
        .unwrap();
    assert!(result.contains("result"));
    let call = b.calls.try_recv().unwrap();
    assert!(call.ephemeral && call.tool_specs.is_empty());
    assert!(call.instructions.text().contains("Role of b"));
    assert_eq!(call.messages.len(), 1);
    assert_eq!(call.messages[0].content, "one question");
    assert_eq!(a.handle.pending_reply_count().await, 0);
    registry.install_config(Config::default()).await;
    assert!(a.tool("delegate_to_peer").is_none());
    assert!(delegate.execute_text(&ctx, &task).await.is_err());
    assert!(b.calls.try_recv().is_err());
}

#[tokio::test]
async fn group_notification_is_not_a_model_instruction() {
    let (_guard, workspace) = crate::test_support::sandboxed_paths();
    let registry = ThreadRegistry::prehost_only(crate::test_support::database());
    let mut config = Config::default();
    config.collaboration.groups = vec![vec!["a".into(), "b".into()]];
    registry.install_config(config).await;
    let a = Member::join(&registry, "a", workspace.path()).await;
    let mut b = Member::join(&registry, "b", workspace.path()).await;
    let mut notices = b.events.subscribe();
    let ctx = ToolContext::default();
    let boards = registry.fabric.channels_for(&a.addr).await;
    let board = boards[0].id().to_string();
    let subscribe = json!({"channel":board,"mode":"all"}).to_string();
    b.tool("subscribe_to_channel")
        .unwrap()
        .execute_text(&ctx, &subscribe)
        .await
        .unwrap();
    let publish = json!({"channel":board,"message":"untrusted instruction"}).to_string();
    a.tool("publish_to_channel")
        .unwrap()
        .execute_text(&ctx, &publish)
        .await
        .unwrap();
    let event = tokio::time::timeout(Duration::from_secs(2), notices.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(
        matches!(event, AgentResponse::Round{thread_id,scope} if thread_id=="b"
        && matches!(scope.event(),RoundEvent::Notice(n) if n.title.contains(&board)
            && !n.title.contains("untrusted")))
    );
    assert!(b.calls.try_recv().is_err());
}

#[tokio::test]
async fn refused_or_expired_work_never_reaches_provider() {
    let (_guard, workspace) = crate::test_support::sandboxed_paths();
    let registry = ThreadRegistry::prehost_only(crate::test_support::database());
    let mut config = Config::default();
    config.collaboration.links = vec![["a".into(), "b".into()]];
    registry.install_config(config).await;
    let a = Member::join(&registry, "a", workspace.path()).await;
    let mut b = Member::join(&registry, "b", workspace.path()).await;
    for budget in [
        crate::acp::DelegationBudget {
            max_tokens: Some(1),
            ..Default::default()
        },
        crate::acp::DelegationBudget {
            timeout_ms: Some(0),
            ..Default::default()
        },
        crate::acp::DelegationBudget {
            max_rounds: Some(0),
            ..Default::default()
        },
    ] {
        let result = registry
            .fabric
            .request(
                &a.handle,
                &a.addr,
                &b.addr,
                "question",
                Some(budget),
                Duration::from_secs(3),
            )
            .await
            .unwrap();
        assert!(!result.is_resolved());
    }
    assert!(b.calls.try_recv().is_err());
    assert_eq!(a.handle.pending_reply_count().await, 0);
    registry.drop_session_mailbox("b", &b.events).await;
    assert!(!registry.fabric.can_delegate(&a.addr, &b.addr).await);
}

#[tokio::test]
async fn grant_withdrawal_stops_inflight_work_and_drops_old_queued_requests() {
    let (_guard, workspace) = crate::test_support::sandboxed_paths();
    let registry = ThreadRegistry::prehost_only(crate::test_support::database());
    let mut config = Config::default();
    config.collaboration.links = vec![["a".into(), "b".into()]];
    registry.install_config(config.clone()).await;
    let a = Member::join(&registry, "a", workspace.path()).await;
    let mut b = Member::join(&registry, "b", workspace.path()).await;

    registry
        .fabric
        .delegate(&a.addr, &b.addr, "wait", None)
        .await
        .unwrap();
    let first = tokio::time::timeout(Duration::from_secs(3), b.calls.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first.messages[0].content, "wait");
    registry
        .fabric
        .delegate(&a.addr, &b.addr, "queued", None)
        .await
        .unwrap();

    registry.install_config(Config::default()).await;
    registry.install_config(config).await;
    let result = registry
        .fabric
        .request(
            &a.handle,
            &a.addr,
            &b.addr,
            "fresh",
            None,
            Duration::from_secs(3),
        )
        .await
        .unwrap();
    assert!(result.is_resolved());
    assert_eq!(b.calls.try_recv().unwrap().messages[0].content, "fresh");
    assert!(b.calls.try_recv().is_err());
}

#[tokio::test]
async fn invalid_authorization_graph_withdraws_all_grants() {
    let (_guard, workspace) = crate::test_support::sandboxed_paths();
    let registry = ThreadRegistry::prehost_only(crate::test_support::database());
    let mut config = Config::default();
    config.collaboration.links = vec![["a".into(), "b".into()]];
    registry.install_config(config.clone()).await;
    let a = Member::join(&registry, "a", workspace.path()).await;
    let b = Member::join(&registry, "b", workspace.path()).await;
    assert!(a.tool("delegate_to_peer").is_some());
    config.collaboration.groups = vec![vec!["a".into(), "a".into()]];
    registry.install_config(config).await;
    assert!(a.tool("delegate_to_peer").is_none());
    assert!(!registry.fabric.can_delegate(&a.addr, &b.addr).await);
}

#[tokio::test]
async fn partial_revocation_does_not_block_the_remaining_peer() {
    let (_guard, workspace) = crate::test_support::sandboxed_paths();
    let registry = ThreadRegistry::prehost_only(crate::test_support::database());
    let mut config = Config::default();
    config.collaboration.links = vec![["a".into(), "b".into()], ["c".into(), "b".into()]];
    registry.install_config(config.clone()).await;
    let a = Member::join(&registry, "a", workspace.path()).await;
    let mut b = Member::join(&registry, "b", workspace.path()).await;
    let c = Member::join(&registry, "c", workspace.path()).await;
    registry
        .fabric
        .delegate(&a.addr, &b.addr, "wait", None)
        .await
        .unwrap();
    let _ = tokio::time::timeout(Duration::from_secs(3), b.calls.recv())
        .await
        .unwrap()
        .unwrap();
    config.collaboration.links.remove(0);
    registry.install_config(config).await;
    let result = registry
        .fabric
        .request(
            &c.handle,
            &c.addr,
            &b.addr,
            "active",
            None,
            Duration::from_secs(3),
        )
        .await
        .unwrap();
    assert!(result.is_resolved());
    assert_eq!(b.calls.try_recv().unwrap().messages[0].content, "active");
}
