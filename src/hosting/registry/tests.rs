use super::*;

#[cfg(test)]
mod attach_refusal_tests {
    //! `[INV-ATTACH-01]`: the server must draw the taxonomy the client
    //! branches on, and draw it from evidence rather than from prose.

    use super::*;

    /// An id with neither a hosted entry nor a durable binding is *gone*: the
    /// client must retire the tab naming it.
    #[tokio::test]
    async fn unknown_session_is_refused_as_gone() {
        let registry = ThreadRegistry::prehost_only(crate::test_support::database());
        match registry
            .resolve(
                ThreadTarget::Attach {
                    id: Some("no-such-session-anywhere".into()),
                },
                Some(std::path::Path::new("/tmp")),
            )
            .await
        {
            ResolveOutcome::Refused { code, message } => {
                assert_eq!(
                    code,
                    Some(nuo_protocol::ERR_SESSION_GONE),
                    "a session with no durable binding is provably gone"
                );
                assert!(message.contains("no-such-session-anywhere"));
            }
            other => panic!("expected a typed refusal, got {}", describe(&other)),
        }
    }

    /// A host that cannot create sessions refuses without inventing a recovery:
    /// `None` is the contract for "no specific taxonomy".
    #[tokio::test]
    async fn missing_host_refuses_without_taxonomy() {
        let registry = ThreadRegistry::prehost_only(crate::test_support::database());
        match registry
            .resolve(
                ThreadTarget::New { options: None },
                Some(std::path::Path::new("/tmp")),
            )
            .await
        {
            ResolveOutcome::Refused { code, .. } => assert_eq!(
                code, None,
                "an unhostable server must not authorize a client-side recovery"
            ),
            other => panic!("expected a typed refusal, got {}", describe(&other)),
        }
    }

    /// Server-authoritative workspace validation: a declared workspace path
    /// must be absolute and exist as a directory on the server, otherwise it is
    /// refused immediately with a clear error rather than silently creating a
    /// broken session.
    #[tokio::test]
    async fn nonexistent_and_relative_workspace_paths_are_refused() {
        let registry = ThreadRegistry::prehost_only(crate::test_support::database());
        let missing = std::path::Path::new("/definitely/nonexistent/nuo/workspace/path");
        match registry
            .resolve(ThreadTarget::New { options: None }, Some(missing))
            .await
        {
            ResolveOutcome::Refused { code, message } => {
                assert_eq!(code, None);
                assert!(
                    message.contains("does not exist on this server"),
                    "unexpected refusal message: {message}"
                );
            }
            other => panic!(
                "expected refusal for nonexistent workspace, got {}",
                describe(&other)
            ),
        }

        let relative = std::path::Path::new("relative/workspace");
        match registry
            .resolve(ThreadTarget::New { options: None }, Some(relative))
            .await
        {
            ResolveOutcome::Refused { code, message } => {
                assert_eq!(code, None);
                assert!(
                    message.contains("must be an absolute path on this server"),
                    "unexpected refusal message: {message}"
                );
            }
            other => panic!(
                "expected refusal for relative workspace, got {}",
                describe(&other)
            ),
        }
    }

    /// An undeclared workspace (`None`) never fabricates the daemon's own cwd
    /// and passes straight through to unbound session creation.
    #[tokio::test]
    async fn undeclared_workspace_passes_validation_for_unbound_create() {
        let registry = ThreadRegistry::prehost_only(crate::test_support::database());
        match registry
            .resolve(ThreadTarget::New { options: None }, None)
            .await
        {
            ResolveOutcome::Refused { code, message } => {
                assert_eq!(code, None);
                assert!(
                    message.contains("cannot create sessions"),
                    "expected host refusal rather than workspace error, got: {message}"
                );
            }
            other => panic!("expected host refusal, got {}", describe(&other)),
        }
    }

    /// The two recoveries must never collapse into one another: a resumable
    /// session that fails to assemble is not a reason to discard its tab.
    #[test]
    fn gone_and_unresumable_are_distinct_codes() {
        assert_ne!(
            nuo_protocol::ERR_SESSION_GONE,
            nuo_protocol::ERR_SESSION_UNRESUMABLE
        );
        let gone = ResolveOutcome::refused(nuo_protocol::ERR_SESSION_GONE, "gone");
        let unresumable = ResolveOutcome::refused(nuo_protocol::ERR_SESSION_UNRESUMABLE, "boom");
        let code = |o: &ResolveOutcome| match o {
            ResolveOutcome::Refused { code, .. } => *code,
            _ => None,
        };
        assert_eq!(code(&gone), Some(nuo_protocol::ERR_SESSION_GONE));
        assert_eq!(
            code(&unresumable),
            Some(nuo_protocol::ERR_SESSION_UNRESUMABLE)
        );
    }

    /// `[INV-ATTACH-03]`: the pre-Welcome claim may do bounded local
    /// identity work only. This is a source-level contract in the same spirit as
    /// the terminal's first-paint test: the compiler cannot see "no network
    /// dependency was introduced into this function", but the text can.
    #[test]
    fn claim_path_is_network_free() {
        let source = include_str!("resolution.rs");
        let start = source
            .find("pub(super) async fn claim(")
            .expect("claim exists");
        let rest = &source[start..];
        let end = rest.find("async fn build(").expect("build follows claim");
        let claim = &rest[..end];
        for forbidden in [
            "assemble_with_store",
            "refresh_oauth",
            "SkillRegistry",
            "fire_session_start",
            "full_transcript",
        ] {
            assert!(
                !claim.contains(forbidden),
                "claim must not perform `{forbidden}` before Welcome"
            );
        }
        assert!(
            claim.contains("spawn_blocking"),
            "the bounded store claim must run on the blocking pool"
        );
        assert_eq!(
            claim.matches("ThreadSession::for_workspace").count(),
            1,
            "claim owns exactly one store open (no transcript load)"
        );
    }

    fn describe(outcome: &ResolveOutcome) -> &'static str {
        match outcome {
            ResolveOutcome::Welcome(_) => "Welcome",
            ResolveOutcome::Pick { .. } => "Pick",
            ResolveOutcome::Refused { .. } => "Refused",
        }
    }
}

#[cfg(test)]
mod acp_fabric_tests {
    use super::*;

    #[tokio::test]
    async fn session_mailbox_registers_and_teardown_unregisters() {
        let registry = ThreadRegistry::prehost_only(crate::test_support::database());

        assert!(registry.hypervisor().await.is_none());

        let (owner, _) = broadcast::channel(1);
        registry
            .register_session_mailbox("s-test", &owner, &CancellationToken::new(), None)
            .await;
        assert!(registry.hypervisor().await.is_some());

        let target_addr = crate::acp::AgentAddress::parse("agent://local/session/s-test").unwrap();
        assert!(registry.fabric().manifest_of(&target_addr).await.is_some());

        let fabric = registry.fabric();
        let endpoint = Arc::downgrade(&fabric.router().endpoint_for(&target_addr).await.unwrap());
        fabric
            .tracker()
            .register(target_addr.clone(), 60, Default::default())
            .await;
        let (stale, _) = broadcast::channel(1);
        registry.drop_session_mailbox("s-test", &stale).await;
        assert!(fabric.router().is_registered(&target_addr).await);
        registry.drop_session_mailbox("s-test", &owner).await;
        assert!(fabric.manifest_of(&target_addr).await.is_none());
        assert!(!fabric.router().is_registered(&target_addr).await);
        assert!(fabric.tracker().get(&target_addr).await.is_none());
        assert!(endpoint.upgrade().is_none());
    }

    #[tokio::test]
    async fn instruction_routing_is_fail_closed_after_teardown() {
        let registry = ThreadRegistry::prehost_only(crate::test_support::database());
        let (owner, _) = broadcast::channel(1);
        registry
            .register_session_mailbox("s-live", &owner, &CancellationToken::new(), None)
            .await;

        let from = crate::acp::AgentAddress::parse("agent://local/hypervisor").unwrap();
        let to = crate::acp::AgentAddress::parse("agent://local/session/s-live").unwrap();
        let envelope = crate::acp::AgentEnvelope::new(
            from.clone(),
            to.clone(),
            crate::acp::MessageIntent::steer("align the retry loop", crate::acp::SteerAction::Note),
        );

        assert!(registry.fabric().dispatch(envelope).await.is_ok());

        registry.drop_session_mailbox("s-live", &owner).await;
        let envelope = crate::acp::AgentEnvelope::new(
            from,
            to,
            crate::acp::MessageIntent::steer("nobody home", crate::acp::SteerAction::Note),
        );
        assert!(registry.fabric().dispatch(envelope).await.is_err());
    }

    #[tokio::test]
    async fn cancelled_claim_closes_existing_and_late_subscriptions_without_touching_replacement() {
        let registry = ThreadRegistry::prehost_only(crate::test_support::database());
        let claim = || {
            let (events, _) = broadcast::channel(4);
            let (req_tx, _) = mpsc::channel(1);
            let (phase, _) = tokio::sync::watch::channel(nuo_protocol::ThreadPhase::Preparing {
                stage: nuo_protocol::PrepareStage::Thread,
            });
            Arc::new(PendingSession {
                id: "same".into(),
                spawn: Default::default(),
                workspace_root: None,
                role: "developer".into(),
                events,
                req_tx,
                phase: Arc::new(phase),
                cancel: CancellationToken::new(),
                done: Arc::new(tokio::sync::Semaphore::new(0)),
                human_channel: Default::default(),
                sync_buffer: Arc::new(Mutex::new(AttachSyncBuffer::new())),
                promoted: Default::default(),
                started_at: std::time::Instant::now(),
            })
        };
        let original = claim();
        let handle = AttachHandle::Building(original.clone());
        registry
            .building
            .lock()
            .await
            .insert(original.id.clone(), original);
        let (_, mut rx) = handle.subscribe();
        registry.end_subscription("same", &handle).await.unwrap();
        assert!(matches!(rx.try_recv(), Ok(AgentResponse::Exit)));
        assert!(matches!(
            handle.subscribe().0,
            nuo_protocol::ThreadPhase::Failed { .. }
        ));
        let replacement = claim();
        registry
            .building
            .lock()
            .await
            .insert(replacement.id.clone(), replacement.clone());
        assert!(registry.end_subscription("same", &handle).await.is_err());
        assert!(handle.wait_until_ready().await.is_err());
        assert!(!replacement.cancel.is_cancelled());
        assert!(registry.cancel_building("same").await);
    }

    async fn promoted_fixture() -> (
        tempfile::TempDir,
        Arc<HostedThread>,
        Arc<PendingSession>,
        mpsc::Receiver<AgentRequest>,
    ) {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().to_owned();
        let session = Arc::new(ThreadSession::for_path(dir.join("session.json")));
        let initial_id = session.id().await;

        let (events_tx, _) = broadcast::channel::<AgentResponse>(16);
        let (req_tx, req_rx) = mpsc::channel::<AgentRequest>(16);
        let (phase_tx, _) = tokio::sync::watch::channel(nuo_protocol::ThreadPhase::Ready);
        let human_channel = Arc::new(nuo_agent::HumanChannel::default());
        let sync_buffer = Arc::new(Mutex::new(AttachSyncBuffer::new()));
        let cancel = CancellationToken::new();

        let pending = Arc::new(PendingSession {
            id: initial_id.clone(),
            spawn: Default::default(),
            workspace_root: Some(dir.clone()),
            role: "developer".to_string(),
            events: events_tx.clone(),
            req_tx: req_tx.clone(),
            phase: Arc::new(phase_tx),
            cancel: cancel.clone(),
            done: Arc::new(tokio::sync::Semaphore::new(1)),
            human_channel: human_channel.clone(),
            sync_buffer: sync_buffer.clone(),
            promoted: Arc::new(std::sync::OnceLock::new()),
            started_at: std::time::Instant::now(),
        });

        let base_overview = ThreadOverview {
            id: initial_id.clone(),
            title: None,
            overview: String::new(),
            created_at: 0,
            updated_at: 0,
            message_count: 0,
            active: true,
            parent_id: None,
            origin: nuo_protocol::ThreadOrigin::Trunk,
            digest: None,
        };
        let tracker = Arc::new(Mutex::new(MonitorTracker::bootstrap(
            super::monitor::base_row(base_overview, Some(dir.as_path()), "developer"),
            ThreadActivity::Idle,
        )));

        let hosted = Arc::new(HostedThread {
            spawn: None,
            workspace_root: Some(dir.clone()),
            human_channel,
            session: session.clone(),
            req_tx,
            events: events_tx,
            cancel,
            driver_done: Arc::new(tokio::sync::Semaphore::new(1)),
            shared_confinement: nuo_protocol::SharedConfinement::new(true),
            tracker,
            security: Arc::new(
                crate::security::workspace::WorkspaceSecurityStore::load_from(
                    dir.join("security.json"),
                ),
            ),
            sync_buffer,
            command_catalog: nuo_protocol::CommandCatalog::default(),
            initial_provider: "mock".to_string(),
            initial_model: "mock-model".to_string(),
            initial_effort: None,
            initial_thinking: None,
            created_at: std::time::Instant::now(),
            agent_for_session_end: None,
        });

        // Simulate promotion at T=0 when the transcript is still empty.
        let _ = pending.promoted.set(Arc::downgrade(&hosted));
        (temp, hosted, pending, req_rx)
    }

    #[tokio::test]
    async fn delegated_spawn_grants_follow_reload_before_and_during_promotion() {
        use crate::composition::role_plugins::SessionSpawn;
        let db = crate::test_support::database();
        let registry = ThreadRegistry::prehost_only(db.clone());
        let (_dir, _hosted, pending, _) = promoted_fixture().await;
        registry
            .building
            .lock()
            .await
            .insert(pending.id.clone(), pending.clone());
        let runtime = Arc::new(nuo_agent::SpawnRuntime::new(
            Arc::new(nuo_protocol::unavailable::NoProvider),
            Default::default(),
            nuo_protocol::SpawnCatalog::builtins(),
        ));
        let spawn = SessionSpawn::new(runtime.clone(), Default::default(), false, &db);
        let mut config = nuo_persistence::config::Config::default();
        config.collaboration.spawn = Some(Vec::new());
        registry.install_config(config.clone()).await;
        let _gate = registry
            .register_spawn(&pending, spawn, &Default::default(), &db)
            .await
            .unwrap();
        assert!(runtime.catalog().is_empty());
        config.collaboration.spawn = Some(vec!["explore".into()]);
        registry.install_config(config.clone()).await;
        assert!(runtime.catalog().get("explore").is_some());
        config.collaboration.spawn = Some(Vec::new());
        registry.install_config(config).await;
        assert!(runtime.catalog().is_empty());
    }

    #[tokio::test]
    async fn scout_alerts_are_passive_and_private_to_the_live_session() {
        use nuo_persistence::config::{Config, Notify, Schedule};
        use nuo_protocol::{NoticeKind, NoticeSeverity, RoundEvent, RoundScope};

        let registry = ThreadRegistry::prehost_only(crate::test_support::database());
        let (_dir, hosted, pending, mut requests) = promoted_fixture().await;
        let (_other_dir, other, _, _) = promoted_fixture().await;
        let id = pending.id.as_str();
        let other_id = other.session.id().await;
        let mut notices = hosted.events.subscribe();
        let mut other_notices = other.events.subscribe();
        let plan: Schedule = serde_json::from_value(serde_json::json!({
            "id": "news", "session": id, "role": "explore", "every_secs": 60,
            "prompt": "private prompt", "tracking": {"notify":"high"}
        }))
        .unwrap();
        let mut config = Config {
            schedules: vec![plan],
            ..Default::default()
        };
        registry.install_config(config.clone()).await;
        let hint = |id: &str, attempt, count, high| crate::schedules::ScheduleAlert {
            schedule_id: id.to_owned(),
            attempt,
            count,
            high,
            completion: None,
        };
        registry.notify_schedule(id, &hint("news", 1, 2, 1)).await;
        assert!(registry.sessions.lock().await.is_empty());
        assert!(registry.building.lock().await.is_empty());
        registry
            .sessions
            .lock()
            .await
            .extend([(id.to_owned(), hosted.clone()), (other_id.clone(), other)]);

        registry
            .notify_schedule(&other_id, &hint("news", 1, 2, 1))
            .await;
        registry.notify_schedule(id, &hint("news", 1, 2, 0)).await;
        registry.notify_schedule(id, &hint("other", 1, 2, 1)).await;
        registry.notify_schedule(id, &hint("news", 1, 0, 1)).await;
        assert!(notices.try_recv().is_err());
        assert!(other_notices.try_recv().is_err());
        registry.notify_schedule(id, &hint("news", 7, 3, 2)).await;
        let AgentResponse::Round {
            thread_id,
            scope:
                RoundScope::Session {
                    event: RoundEvent::Notice(notice),
                },
        } = notices.try_recv().unwrap()
        else {
            panic!("expected a passive notice")
        };
        assert_eq!(thread_id, id);
        assert_eq!(notice.kind, NoticeKind::ReviewAlert);
        assert_eq!(notice.severity, NoticeSeverity::Warning);
        assert_eq!(notice.id, "scout/news/7");
        assert!(
            notice
                .title
                .contains("2 new or updated findings (2 high priority)")
        );
        assert!(
            notice
                .body
                .as_ref()
                .unwrap()
                .contains("nuo-server schedule show news")
        );
        assert!(!format!("{notice:?}").contains("private prompt"));
        assert!(other_notices.try_recv().is_err());
        assert!(requests.try_recv().is_err());

        config.schedules[0].tracking.as_mut().unwrap().notify = Notify::Off;
        registry.install_config(config.clone()).await;
        registry.notify_schedule(id, &hint("news", 8, 1, 1)).await;
        assert!(notices.try_recv().is_err());
        config.schedules[0].tracking.as_mut().unwrap().notify = Notify::All;
        registry.install_config(config).await;
        registry.notify_schedule(id, &hint("news", 9, 1, 0)).await;
        assert!(notices.try_recv().is_ok());
        hosted.session.reset().await.unwrap();
        registry.notify_schedule(id, &hint("news", 10, 1, 1)).await;
        assert!(notices.try_recv().is_err());
    }

    #[tokio::test]
    async fn scout_completion_without_changes_replays_metadata_once_until_ack() {
        let (_guard, _root) = crate::test_support::sandboxed_paths();
        let db = crate::test_support::database();
        let registry = ThreadRegistry::prehost_only(db.clone());
        let (_dir, hosted, pending, mut requests) = promoted_fixture().await;
        let id = pending.id.clone();
        let handle = AttachHandle::Building(pending);
        let mut notices = hosted.events.subscribe();
        registry.sessions.lock().await.insert(id.clone(), hosted);
        registry
            .install_config(nuo_persistence::config::Config {
                schedules: serde_json::from_value(serde_json::json!([{
                    "id":"completed","session":id,"role":"explore","prompt":"private prompt",
                    "every_secs":60,"max_runs":2,"tracking":{"notify":"high"},
                    "goal":{"domains":["rust"],"min_interval_secs":60,"max_interval_secs":600}
                }]))
                .unwrap(),
                ..Default::default()
            })
            .await;
        let stop = CancellationToken::new();
        let (tx, mut rx) = mpsc::channel(1);
        let task = tokio::spawn(crate::schedules::serve(
            db,
            registry.schedule_config(),
            Arc::new(|_, _| {
                Box::pin(async {
                    Ok(
                        r#"{"findings":[],"report":"private report","decision":{"action":"stop"}}"#
                            .into(),
                    )
                })
            }),
            tx,
            stop.clone(),
        ));
        let (owner, alert) = tokio::time::timeout(std::time::Duration::from_secs(8), rx.recv())
            .await
            .unwrap()
            .unwrap();
        stop.cancel();
        task.await.unwrap();
        assert_eq!(owner, id);
        assert_eq!(alert.count, 0);
        registry.notify_schedule(&id, &alert).await;
        let live = notices.try_recv().unwrap();
        let replay = registry.schedule_on_attach(&id, &handle).await.unwrap();
        for event in [live, replay] {
            let message = serde_json::to_string(&event).unwrap();
            assert!(message.contains("final report"));
            assert!(message.contains("nuo-server schedule show completed"));
            assert!(!message.contains("private"));
        }
        assert!(requests.try_recv().is_err());
        crate::schedules::acknowledge("completed", alert.attempt).unwrap();
        assert!(registry.schedule_on_attach(&id, &handle).await.is_none());
    }

    #[tokio::test]
    async fn reconnect_replays_only_an_unacknowledged_update_for_this_subscription() {
        use nuo_persistence::config::Config;
        use std::time::Duration;
        let (_guard, _root) = crate::test_support::sandboxed_paths();
        let db = crate::test_support::database();
        let registry = ThreadRegistry::prehost_only(db.clone());
        let (_dir, hosted, pending, mut requests) = promoted_fixture().await;
        let id = pending.id.clone();
        let handle = AttachHandle::Building(pending);
        let mut other_client = hosted.events.subscribe();
        registry.sessions.lock().await.insert(id.clone(), hosted);
        let mut config = Config {
            schedules: serde_json::from_value(serde_json::json!([
                {"id":"source","session":id,"role":"explore","prompt":"private prompt",
                 "every_secs":60,"max_runs":1,"tracking":{"notify":"off"}},
                {"id":"digest","session":id,"role":"explore","prompt":"private prompt",
                 "on_change":"source","max_runs":1,"tracking":{"notify":"high"}}
            ]))
            .unwrap(),
            ..Default::default()
        };
        registry.install_config(config.clone()).await;
        let stop = CancellationToken::new();
        let (tx, mut rx) = mpsc::channel(2);
        let engine = tokio::spawn(crate::schedules::serve(
            db,
            registry.schedule_config(),
            Arc::new(|_, _| {
                Box::pin(async {
                    Ok(serde_json::json!({"findings":[{
                        "key":"result", "url":"https://example.com/source",
                        "summary":"private model output", "priority":"high"
                    }]})
                    .to_string()
                    .into())
                })
            }),
            tx,
            stop.clone(),
        ));
        let (owner, alert) = tokio::time::timeout(Duration::from_secs(8), rx.recv())
            .await
            .unwrap()
            .unwrap();
        stop.cancel();
        engine.await.unwrap();
        assert_eq!(owner, id);
        assert_eq!(alert.schedule_id, "digest");

        let replay = registry.schedule_on_attach(&id, &handle).await.unwrap();
        let text = serde_json::to_string(&replay).unwrap();
        assert!(text.contains("nuo-server schedule show digest"));
        assert!(!text.contains("private"));
        assert!(!text.contains("example.com"));
        assert!(other_client.try_recv().is_err());
        assert!(requests.try_recv().is_err());
        assert!(
            registry
                .schedule_on_attach("another", &handle)
                .await
                .is_none()
        );
        config.schedules[0].enabled = false;
        registry.install_config(config.clone()).await;
        assert!(registry.schedule_on_attach(&id, &handle).await.is_none());
        config.schedules[0].enabled = true;
        registry.install_config(config).await;
        assert!(registry.schedule_on_attach(&id, &handle).await.is_some());
        crate::schedules::acknowledge("digest", alert.attempt).unwrap();
        assert!(registry.schedule_on_attach(&id, &handle).await.is_none());
    }

    /// Regression test: a connection that subscribed while a thread was still
    /// `Building` holds `AttachHandle::Building(pending)` for the life of the
    /// subscription. Once promoted to a live `HostedThread`, subsequent calls
    /// to `handle.snapshot()` (on broadcast lag re-anchor or re-subscribe) MUST
    /// read live state from the `HostedThread` rather than replaying the frozen
    /// attach-time snapshot — and once the `HostedThread` is dropped,
    /// `handle.snapshot()` MUST return `None` rather than a stale copy.
    #[tokio::test]
    async fn promoted_building_handle_returns_live_snapshot_and_live_session_id() {
        let (_dir, hosted, pending, _req_rx) = promoted_fixture().await;
        let initial_id = pending.id.clone();
        let session = hosted.session.clone();
        let initial_snapshot = crate::hosting::snapshot::build_full_session_snapshot(&hosted).await;
        assert!(initial_snapshot.messages.is_empty());
        // A stale driver cannot remove the entry of a replacement driver
        // with the same durable ID. Its different event bus proves identity.
        let registry = ThreadRegistry::prehost_only(crate::test_support::database());
        registry
            .sessions
            .lock()
            .await
            .insert(initial_id.clone(), hosted.clone());
        let (stale, _) = broadcast::channel(1);
        registry
            .evict_crashed_session(&initial_id, &CancellationToken::new(), stale, None)
            .await;
        assert!(registry.get(&initial_id).await.is_some());
        assert!(!hosted.cancel.is_cancelled());
        let attached = hosted.events.subscribe();
        assert!(registry.suspend_session(&initial_id).await.is_err());
        drop(attached);
        registry.sessions.lock().await.remove(&initial_id);

        let handle = AttachHandle::Building(pending);
        let ready = handle.clone().wait_until_ready().await.unwrap();
        assert!(Arc::ptr_eq(&ready, &hosted));
        drop(ready);

        // Now append turns to the live session (simulating normal conversation).
        session
            .commit_turn(nuo_persistence::CommitTurn::new(&[
                nuo_protocol::Message::new(nuo_protocol::Role::User, "turn 1 prompt"),
                nuo_protocol::Message::new(nuo_protocol::Role::Assistant, "turn 1 answer"),
            ]))
            .await
            .unwrap();
        session
            .commit_turn(nuo_persistence::CommitTurn::new(&[
                nuo_protocol::Message::new(nuo_protocol::Role::User, "turn 2 prompt"),
                nuo_protocol::Message::new(nuo_protocol::Role::Assistant, "turn 2 answer"),
            ]))
            .await
            .unwrap();

        // Lag re-anchor / re-subscribe through the `Building` handle MUST see all 4 live messages.
        let live_snapshot = handle
            .snapshot()
            .await
            .expect("promoted building handle must return live snapshot");
        let contents: Vec<&str> = live_snapshot
            .messages
            .iter()
            .map(|m| m.content.as_str())
            .collect();
        assert_eq!(
            contents,
            vec![
                "turn 1 prompt",
                "turn 1 answer",
                "turn 2 prompt",
                "turn 2 answer",
            ],
            "promoted building handle must never replay the frozen T=0 empty snapshot"
        );

        // After an in-place reset (e.g. `/new`), `session_id()` must follow the live session.
        let next_id = session.reset().await.unwrap();
        assert_ne!(next_id, initial_id);
        assert_eq!(handle.session_id().await, next_id);

        // Once the promoted `HostedThread` is dropped/evicted, `snapshot()` must
        // return `None` rather than falling back to the frozen T=0 snapshot.
        drop(hosted);
        assert!(
            handle.snapshot().await.is_none(),
            "evicted promoted handle must not replay stale attach-time snapshot"
        );
        assert!(handle.wait_until_ready().await.is_err());
    }
}
