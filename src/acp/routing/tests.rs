//! Small real networks exercise policy, delivery, and board operations together.
use crate::acp::*;
use std::sync::Arc;
use std::time::Duration;

fn addr(id: &str) -> AgentAddress {
    AgentAddress::new("local", format!("session/{id}")).unwrap()
}

async fn member(fabric: &Fabric, id: &str, root: &str) -> Mailbox {
    fabric
        .join_hosted(
            AgentManifest::new(addr(id), id, "participant"),
            4,
            Some(root.into()),
        )
        .await
}

fn network(groups: &[Vec<String>], links: &[[String; 2]]) -> Fabric {
    Fabric::with_policy(
        "local",
        Arc::new(CollaborationPolicy::from_sessions(groups, links).unwrap()),
    )
}

#[test]
fn invalid_rules_are_not_silently_normalized() {
    for group in [
        vec!["a"],
        vec!["a", "a"],
        vec!["a", ""],
        vec!["a", "/other"],
        vec!["a", " b"],
    ] {
        assert!(
            CollaborationPolicy::from_sessions(
                &[group.into_iter().map(str::to_owned).collect()],
                &[]
            )
            .is_err()
        );
    }
    assert!(CollaborationPolicy::from_sessions(&[], &[["a".into(), "a".into()]]).is_err());
}

#[tokio::test]
async fn default_and_unbound_sessions_cannot_collaborate() {
    let f = Fabric::new("local");
    let _a = member(&f, "a", "/one").await;
    let _b = member(&f, "b", "/one").await;
    assert!(!f.can_delegate(&addr("a"), &addr("b")).await);
    let _c = f
        .join(AgentManifest::new(addr("c"), "c", "unbound"), 4)
        .await;
    let _d = member(&f, "d", "/two").await;
    f.set_routing_policy(Arc::new(
        CollaborationPolicy::from_sessions(
            &[vec!["a".into(), "b".into(), "c".into(), "d".into()]],
            &[],
        )
        .unwrap(),
    ))
    .await;
    let peers = f.peers_of(&addr("a")).await;
    assert_eq!(peers.len(), 1);
    assert_eq!(peers[0].address, addr("b"));
    assert!(f.peers_of(&addr("c")).await.is_empty());
    for id in ["a", "c", "d"] {
        let envelope =
            AgentEnvelope::new(addr("a"), addr(id), MessageIntent::delegate("unauthorized"));
        assert!(matches!(
            f.dispatch(envelope).await,
            Err(ProtocolError::PolicyDenied(_))
        ));
    }
    let board = f.channels_for(&addr("a")).await.pop().unwrap();
    assert!(
        !f.channels_for(&addr("d"))
            .await
            .iter()
            .any(|c| c.id() == board.id())
    );
    assert!(f.read_channel(&addr("d"), board.id(), 1).await.is_err());
}

#[tokio::test]
async fn hub_delegates_in_parallel_without_granting_siblings_or_control() {
    let f = network(
        &[],
        &[["hub".into(), "b".into()], ["hub".into(), "c".into()]],
    );
    let hub = member(&f, "hub", "/project").await;
    let mut b = member(&f, "b", "/project").await;
    let mut c = member(&f, "c", "/project").await;
    assert_eq!(f.peers_of(&addr("hub")).await.len(), 2);
    assert!(f.peers_of(&addr("b")).await.is_empty());
    assert!(
        f.delegate(&addr("b"), &addr("hub"), "reverse", None)
            .await
            .is_err()
    );
    assert!(
        f.delegate(&addr("b"), &addr("c"), "lateral", None)
            .await
            .is_err()
    );
    assert!(
        f.dispatch(AgentEnvelope::new(
            addr("hub"),
            addr("b"),
            MessageIntent::steer("control", SteerAction::Note)
        ))
        .await
        .is_err()
    );

    let h = hub.handle();
    let budget = Duration::from_secs(2);
    let (hub, bid, cid) = (addr("hub"), addr("b"), addr("c"));
    let (first, second, ()) = tokio::join!(
        f.request(&h, &hub, &bid, "first", None, budget),
        f.request(&h, &hub, &cid, "second", None, budget),
        async {
            let one = b.recv().await.unwrap();
            let two = c.recv().await.unwrap();
            // Even a permitted responder cannot settle a sibling's task.
            f.dispatch(one.reply(cid.clone(), MessageIntent::resolve("forged")))
                .await
                .unwrap();
            f.dispatch(two.reply(cid.clone(), MessageIntent::reject("busy")))
                .await
                .unwrap();
            f.dispatch(one.reply(bid.clone(), MessageIntent::resolve("done")))
                .await
                .unwrap();
        }
    );
    assert_eq!(first.unwrap().output(), Some("done"));
    assert!(!second.unwrap().is_resolved());
    assert_eq!(h.pending_reply_count().await, 0);
}

#[tokio::test]
async fn pipeline_spends_one_hop_per_stage() {
    let f = network(
        &[],
        &[
            ["a".into(), "b".into()],
            ["b".into(), "c".into()],
            ["c".into(), "a".into()],
        ],
    );
    let _a = member(&f, "a", "/project").await;
    let mut b = member(&f, "b", "/project").await;
    let mut c = member(&f, "c", "/project").await;
    let allowance = DelegationBudget {
        remaining_hops: 2,
        ..Default::default()
    };
    f.delegate(&addr("a"), &addr("b"), "investigate", Some(allowance))
        .await
        .unwrap();
    let first = b.recv().await.unwrap();
    assert_eq!(first.budget.unwrap().remaining_hops, 1);
    f.delegate(&addr("b"), &addr("c"), "verify", first.budget)
        .await
        .unwrap();
    let second = c.recv().await.unwrap();
    assert_eq!(second.budget.unwrap().remaining_hops, 0);
    assert!(matches!(
        f.delegate(&addr("c"), &addr("a"), "repeat", second.budget)
            .await,
        Err(ProtocolError::HopLimitExceeded(_))
    ));
}

#[tokio::test]
async fn overlapping_mesh_groups_do_not_merge_boards_or_discovery() {
    let f = network(
        &[
            vec!["a".into(), "b".into(), "c".into()],
            vec!["b".into(), "d".into()],
        ],
        &[],
    );
    let _a = member(&f, "a", "/project").await;
    let mut b = member(&f, "b", "/project").await;
    let mut c = member(&f, "c", "/project").await;
    let _d = member(&f, "d", "/project").await;
    assert_eq!(f.peers_of(&addr("b")).await.len(), 3);
    assert_eq!(f.peers_of(&addr("d")).await.len(), 1);
    assert!(f.can_delegate(&addr("a"), &addr("c")).await);
    assert!(f.can_delegate(&addr("c"), &addr("a")).await);
    let root = f.channels_for(&addr("a")).await.pop().unwrap();
    let id = ChannelId::new(format!("{}/findings", root.id())).unwrap();
    assert!(f.create_channel(&addr("a"), id.clone()).await.unwrap());
    assert_eq!(f.channels_for(&addr("b")).await.len(), 3);
    assert_eq!(f.channels_for(&addr("d")).await.len(), 1);
    assert!(f.create_channel(&addr("d"), id.clone()).await.is_err());
    assert!(f.read_channel(&addr("d"), &id, 3).await.is_err());
    assert!(f.publish(&addr("d"), &id, "inject", vec![]).await.is_err());
    assert!(
        f.subscribe(&addr("d"), &id, SubscriptionMode::All)
            .await
            .is_err()
    );
    assert!(
        f.publish(&addr("a"), &id, "mention", vec![addr("d")])
            .await
            .is_err()
    );
    f.subscribe(
        &addr("b"),
        &id,
        SubscriptionMode::Filtered(SubscriptionFilter::new(["source"])),
    )
    .await
    .unwrap();
    f.subscribe(&addr("c"), &id, SubscriptionMode::MentionsOnly)
        .await
        .unwrap();
    let (_, woke) = f
        .publish(&addr("a"), &id, "source identified", vec![])
        .await
        .unwrap();
    assert_eq!(woke, vec![addr("b")]);
    assert!(matches!(
        b.try_recv().unwrap().intent,
        MessageIntent::ChannelNotify(_)
    ));
    assert!(c.try_recv().is_err());
    let (_, woke) = f
        .publish(&addr("b"), &id, "verify", vec![addr("c")])
        .await
        .unwrap();
    assert_eq!(woke, vec![addr("c")]);
    assert!(matches!(
        c.try_recv().unwrap().intent,
        MessageIntent::ChannelNotify(_)
    ));
    f.publish(&addr("c"), &id, "verified", vec![])
        .await
        .unwrap();
    let entries = f.read_channel(&addr("a"), &id, 10).await.unwrap();
    assert_eq!(entries.iter().map(|m| m.seq).collect::<Vec<_>>(), [1, 2, 3]);
    assert_eq!(entries[2].body, "verified");
    f.set_routing_policy(Arc::new(CollaborationPolicy::default()))
        .await;
    assert!(f.read_channel(&addr("a"), &id, 3).await.is_err());
    assert!(!f.can_delegate(&addr("a"), &addr("b")).await);
}

#[tokio::test]
async fn abort_and_timeout_release_registration_even_if_delivery_blocks() {
    let f = network(&[], &[["a".into(), "b".into()]]);
    let a = member(&f, "a", "/project").await;
    let mut b = member(&f, "b", "/project").await;
    let h = a.handle();
    let (a, bid) = (addr("a"), addr("b"));
    let request = f.request(&h, &a, &bid, "cancel", None, Duration::from_secs(2));
    let pending = tokio::select! {
        msg = b.recv() => msg.unwrap(),
        _ = request => panic!("expected a request without a result"),
    };
    assert_eq!(h.pending_reply_count().await, 0);
    f.dispatch(pending.reply(bid.clone(), MessageIntent::resolve("late")))
        .await
        .unwrap();
    for _ in 0..4 {
        f.delegate(&a, &bid, "fill inbox", None).await.unwrap();
    }
    assert!(matches!(
        f.request(&h, &a, &bid, "overflow", None, Duration::from_millis(10))
            .await,
        Err(ProtocolError::RequestTimeout(_))
    ));
    assert_eq!(h.pending_reply_count().await, 0);
}

#[tokio::test]
async fn replaced_mailbox_is_not_authorized_to_reuse_an_address() {
    let f = network(&[vec!["a".into(), "b".into()]], &[]);
    let previous = member(&f, "a", "/project").await;
    let _active = member(&f, "a", "/project").await;
    let mut b = member(&f, "b", "/project").await;
    let old = previous.handle();
    assert!(matches!(
        f.request(
            &old,
            &addr("a"),
            &addr("b"),
            "stale",
            None,
            Duration::from_secs(1)
        )
        .await,
        Err(ProtocolError::PolicyDenied(_))
    ));
    assert!(b.try_recv().is_err());
    assert_eq!(old.pending_reply_count().await, 0);
}

#[tokio::test]
async fn supervision_is_independent_of_peer_and_delegation_access() {
    let mut policy = CollaborationPolicy::default();
    policy
        .grant(addr("lead"), addr("worker"), LinkAction::Steer)
        .unwrap();
    assert!(policy.can_initiate(&addr("lead"), LinkAction::Steer));
    assert!(!policy.can_initiate(&addr("lead"), LinkAction::Delegate));
    let f = Fabric::with_policy("local", Arc::new(policy));
    let _lead = member(&f, "lead", "/project").await;
    let mut worker = member(&f, "worker", "/project").await;
    assert!(f.peers_of(&addr("lead")).await.is_empty());
    assert!(
        f.delegate(&addr("lead"), &addr("worker"), "ungranted", None)
            .await
            .is_err()
    );
    f.dispatch(AgentEnvelope::new(
        addr("lead"),
        addr("worker"),
        MessageIntent::steer("guidance", SteerAction::Note),
    ))
    .await
    .unwrap();
    assert!(matches!(
        worker.try_recv().unwrap().intent,
        MessageIntent::Steer(_)
    ));
    assert!(
        f.dispatch(AgentEnvelope::new(
            addr("worker"),
            addr("lead"),
            MessageIntent::steer("upward", SteerAction::Note)
        ))
        .await
        .is_err()
    );
}

#[tokio::test]
async fn competing_workers_share_one_owner_until_release_or_departure() {
    let f = network(&[vec!["a".into(), "b".into(), "c".into()]], &[]);
    let _a = member(&f, "a", "/project").await;
    let _b = member(&f, "b", "/project").await;
    let _c = member(&f, "c", "/project").await;
    let _d = member(&f, "d", "/project").await;
    let root = f.channels_for(&addr("a")).await.pop().unwrap();
    let board = ChannelId::new(format!("{}/work", root.id())).unwrap();
    f.open_channel_with_capacity(board.clone(), 2).await;
    let (note, _) = f
        .publish(&addr("a"), &board, "for context", vec![])
        .await
        .unwrap();
    assert!(
        f.update_task(&addr("b"), &board, note.seq, TaskAction::Claim)
            .await
            .is_err()
    );
    let (job, _) = f
        .publish_task(&addr("a"), &board, "research", vec![])
        .await
        .unwrap();
    assert_eq!(job.task, Some(BoardTask::Open));
    assert!(
        f.update_task(&addr("d"), &board, job.seq, TaskAction::Claim)
            .await
            .is_err()
    );
    let (b, c) = (addr("b"), addr("c"));
    let (one, two) = tokio::join!(
        f.update_task(&b, &board, job.seq, TaskAction::Claim),
        f.update_task(&c, &board, job.seq, TaskAction::Claim)
    );
    assert_ne!(one.is_ok(), two.is_ok());
    let (winner, other) = if one.is_ok() { (&b, &c) } else { (&c, &b) };
    for forbidden in [TaskAction::Release, TaskAction::Close] {
        assert!(
            f.update_task(other, &board, job.seq, forbidden)
                .await
                .is_err()
        );
    }
    f.update_task(winner, &board, job.seq, TaskAction::Release)
        .await
        .unwrap();
    f.update_task(other, &board, job.seq, TaskAction::Claim)
        .await
        .unwrap();
    f.leave(other).await;
    f.update_task(winner, &board, job.seq, TaskAction::Claim)
        .await
        .unwrap();
    f.update_task(winner, &board, job.seq, TaskAction::Close)
        .await
        .unwrap();
    f.leave(winner).await;
    let latest = f
        .read_channel(&addr("a"), &board, 1)
        .await
        .unwrap()
        .pop()
        .unwrap();
    assert_eq!(latest.task, Some(BoardTask::Closed(winner.clone())));
    assert!(
        f.update_task(&addr("a"), &board, job.seq, TaskAction::Claim)
            .await
            .is_err()
    );
    let (claimed, _) = f
        .publish_task(&addr("a"), &board, "stale", vec![])
        .await
        .unwrap();
    f.update_task(&addr("a"), &board, claimed.seq, TaskAction::Claim)
        .await
        .unwrap();
    for _ in 0..2 {
        f.publish(&addr("a"), &board, "newer", vec![])
            .await
            .unwrap();
    }
    assert!(
        f.update_task(&addr("a"), &board, claimed.seq, TaskAction::Close)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn board_tools_distinguish_tasks_and_reject_a_replaced_session() {
    use nuo_tool_sdk::ToolContext;
    use serde_json::json;
    let f = network(&[vec!["a".into(), "b".into()]], &[]);
    let a = member(&f, "a", "/project").await;
    let _b = member(&f, "b", "/project").await;
    let tools = create_acp_tools(Arc::new(AcpToolContext::for_fabric(
        addr("a"),
        f.clone(),
        a.handle(),
        Duration::from_secs(1),
    )));
    let tool = |name: &str| tools.iter().find(|t| t.name() == name).unwrap();
    let ctx = ToolContext::default();
    let id = f.channels_for(&addr("a")).await.pop().unwrap().id().clone();
    let channels = tool("list_channels")
        .execute(&ctx, json!({}))
        .await
        .unwrap();
    assert!(channels.to_text().contains(id.as_str()));
    assert!(channels.to_text().contains(addr("b").as_str()));
    tool("publish_to_channel")
        .execute(&ctx, json!({"channel":id,"message":"start","task":true}))
        .await
        .unwrap();
    let args = json!({"channel":id,"seq":1,"action":"claim"});
    tool("update_channel_task")
        .execute(&ctx, args)
        .await
        .unwrap();
    let text = tool("read_channel")
        .execute(&ctx, json!({"channel":id}))
        .await
        .unwrap()
        .to_text();
    assert!(text.contains("claimed by agent://local/session/a"));
    let next = tool("read_channel")
        .execute(&ctx, json!({"channel":id,"after":1}))
        .await
        .unwrap();
    assert!(
        !next
            .to_text()
            .contains("claimed by agent://local/session/a")
    );
    let _new = member(&f, "a", "/project").await;
    assert!(
        tool("list_channels")
            .execute(&ctx, json!({}))
            .await
            .is_err()
    );
    assert!(
        tool("publish_to_channel")
            .execute(&ctx, json!({"channel":id,"message":"stale"}))
            .await
            .is_err()
    );
    assert_eq!(
        f.read_channel(&addr("a"), &id, 1).await.unwrap()[0].task,
        Some(BoardTask::Open)
    );
}

#[tokio::test]
async fn channel_fanout_is_bounded_and_resilient_to_slow_members() {
    use super::fabric::{MAX_BOARD_MENTIONS, MAX_BOARD_MESSAGE_BYTES, MAX_GROUP_SUBCHANNELS};
    let f = network(&[vec!["a".into(), "b".into(), "c".into()]], &[]);
    let _a = member(&f, "a", "/project").await;
    let _b = member(&f, "b", "/project").await;
    let mut c = member(&f, "c", "/project").await;
    let board = f.channels_for(&addr("a")).await.pop().unwrap();
    let id = board.id();
    for i in 0..MAX_GROUP_SUBCHANNELS {
        let sub = ChannelId::new(format!("{id}/sub{i}")).unwrap();
        assert!(f.create_channel(&addr("b"), sub).await.unwrap());
    }
    assert!(
        f.create_channel(&addr("a"), ChannelId::new(format!("{id}/extra")).unwrap())
            .await
            .is_err()
    );
    assert!(
        f.publish(
            &addr("a"),
            id,
            "x".repeat(MAX_BOARD_MESSAGE_BYTES + 1),
            Vec::new()
        )
        .await
        .is_err()
    );
    assert!(
        f.publish(
            &addr("a"),
            id,
            "test",
            vec![addr("c"); MAX_BOARD_MENTIONS + 1]
        )
        .await
        .is_err()
    );
    f.subscribe(&addr("b"), id, SubscriptionMode::All)
        .await
        .unwrap();
    f.subscribe(&addr("c"), id, SubscriptionMode::All)
        .await
        .unwrap();
    for _ in 0..5 {
        tokio::time::timeout(
            Duration::from_secs(1),
            f.publish(&addr("a"), id, "update", vec![]),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(c.try_recv().is_ok());
    }
    assert_eq!(f.read_channel(&addr("b"), id, 6).await.unwrap().len(), 5);
}
