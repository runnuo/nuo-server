use super::{
    patrol::{observe, run},
    planning::adaptive,
    *,
};
use crate::schedules::signals::{Vote, Votes, ballot};
use nuo_persistence::config::Governance;

#[tokio::test]
async fn revocation_while_waiting_for_a_ballot_prevents_the_transition_and_first_claim() {
    let (_paths, temp) = crate::test_support::sandboxed_paths();
    let db = PersistenceHandle::spawn(temp.path().join("team.db"), None);
    let mut plan = adaptive(12);
    plan.team.as_mut().unwrap().governance = Some(Governance {
        candidates: vec![Scout {
            domain: "ecosystem".into(),
            role: "explore".into(),
        }],
        auto_add: vec![],
    });
    plan.validate().unwrap();
    let mut cursor = Cursor::load(&db, &plan).await.unwrap();
    let claim = item("release", "New compiler", "normal");
    run(&mut cursor.record, &plan, 0, observe(vec![claim]));
    run(&mut cursor.record, &plan, 0, observe(vec![]));
    run(
        &mut cursor.record,
        &plan,
        0,
        json!({
            "report":"Assess downstream impact.",
            "proposals":[{"action":"add","domain":"ecosystem","key":"release","rationale":"Track adoption"}]
        }),
    );
    cursor.commit(&db).await.unwrap();
    let before = json!(&cursor.record);

    // An owner has approved the change and still holds the companion lock.
    let mut owner = ballot(&plan.id).unwrap();
    let mut votes = Votes::new();
    let review = cursor.record.governance_review(&mut votes, None).unwrap();
    let reference = review["proposals"][0]["id"].as_str().unwrap();
    let preview = cursor
        .record
        .governance_review(&mut votes, Some((Vote::Approve, reference)))
        .unwrap();
    assert_eq!(preview["next_roster"][2]["domain"], "ecosystem");
    owner.save(votes.clone()).unwrap();

    let worker = schedules::Worker {
        db: db.clone(),
        plan: plan.clone(),
        execute: Arc::new(|_, _| panic!("revoked patrol must not dispatch")),
        slots: Arc::new(tokio::sync::Semaphore::new(1)),
        changes: tokio::sync::broadcast::Sender::new(1),
        notices: mpsc::channel(1).0,
        stop: CancellationToken::new(),
        config: Arc::new(RwLock::new(Config {
            schedules: vec![plan.clone()],
            ..Default::default()
        })),
    };
    assert!(worker.current().await);

    // With the slot and config lock available, polling once reaches the
    // ballot wait. Suppress cooperative yields so a pending poll cannot be
    // caused by a spent task budget. No sleeps or timing race are involved.
    let mut pending = Box::pin(tokio::task::unconstrained(worker.run_team(&mut cursor)));
    assert!(futures::poll!(&mut pending).is_pending());
    assert_eq!(worker.slots.available_permits(), 0);
    worker.config.write().await.collaboration.spawn = Some(vec!["skill".into()]);
    drop(owner);
    tokio::time::timeout(std::time::Duration::from_secs(5), pending)
        .await
        .unwrap()
        .unwrap();

    assert!(worker.stop.is_cancelled());
    assert_eq!(worker.slots.available_permits(), 1);
    assert_eq!(json!(&cursor.record), before);
    let restored = Cursor::load(&db, &plan).await.unwrap();
    assert_eq!(json!(restored.record), before);
    assert_eq!(ballot(&plan.id).unwrap().votes(), &votes);
}
