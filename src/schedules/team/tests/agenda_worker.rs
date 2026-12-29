use super::{
    patrol::{observe, run},
    planning::adaptive,
    *,
};
use crate::schedules::signals::{self, AgendaAction};

const QUESTION: &str = "Which release first included both changes?";

#[tokio::test]
async fn worker_seals_a_manual_agenda_vote_with_the_first_claim_and_uses_exactly_five_slots() {
    let (_paths, temp) = crate::test_support::sandboxed_paths();
    let db = PersistenceHandle::spawn(temp.path().join("agenda-worker.db"), None);
    let mut plan = adaptive(8);
    let team = plan.team.as_mut().unwrap();
    team.exploration = Some(Default::default());
    team.agenda = Some(Default::default());
    team.patrol.as_mut().unwrap().runs_per_cycle = 5;
    plan.validate().unwrap();

    // Three completed claims leave exactly enough for two surveys, one
    // investigation, an independent check and the final report.
    let mut cursor = Cursor::load(&db, &plan).await.unwrap();
    let start = Timestamp::now().as_second() - now().as_second() - 300;
    for finding in [
        item("compiler", "Compiler changed", "normal"),
        item("cargo", "Cargo changed", "normal"),
    ] {
        run(&mut cursor.record, &plan, start, observe(vec![finding]));
    }
    run(
        &mut cursor.record,
        &plan,
        start,
        json!({"report":"Initial survey","agenda":[{"question":QUESTION,"keys":["compiler","cargo"]}]}),
    );
    cursor.commit(&db).await.unwrap();
    let initial = json!(cursor.record);
    let issue_id = {
        let mut ballot = signals::ballot(&plan.id).unwrap();
        let mut votes = ballot.agenda().clone();
        let view = cursor
            .record
            .agenda_review(&mut votes, None, ballot.ratings())
            .unwrap();
        let issue = &view["items"][0];
        assert_eq!(issue["status"], "proposed");
        assert_eq!(issue["will_start"], false);
        let reference = issue["reference"].as_str().unwrap();
        let preview = cursor
            .record
            .agenda_review(
                &mut votes,
                Some((reference, AgendaAction::Approve)),
                ballot.ratings(),
            )
            .unwrap();
        assert_eq!(preview["items"][0]["will_start"], true);
        ballot.save_agenda(votes).unwrap();
        issue["id"].as_str().unwrap().to_owned()
    };
    assert_eq!(signals::ballot(&plan.id).unwrap().agenda().len(), 1);
    assert_eq!(
        json!(Cursor::load(&db, &plan).await.unwrap().record),
        initial
    );

    // Inspect the persisted claim from inside the mock executor. A single
    // admission permit makes every observation correspond to one active child.
    let (send, mut receive) = mpsc::unbounded_channel();
    let storage = db.clone();
    let result = item("release", "Both shipped in version 1.90", "normal");
    let answer = json!({"findings":[result]});
    let worker = schedules::Worker {
        db: db.clone(),
        plan: plan.clone(),
        execute: Arc::new(move |task, _| {
            let storage = storage.clone();
            let send = send.clone();
            let answer = answer.clone();
            Box::pin(async move {
                let saved = Cursor::load(&storage, &task.plan).await?.record;
                let turn = saved
                    .team
                    .as_ref()
                    .and_then(|t| t.turns.last())
                    .ok_or("missing claim")?;
                let reply = match &turn.work {
                    Work::Survey { .. } => observe(vec![]),
                    Work::Explore { issue: Some(_), .. } | Work::VerifyDiscovery { .. } => answer,
                    Work::Synthesize => json!({"report":"Both changes confirmed"}),
                    _ => return Err("unexpected work".into()),
                };
                send.send((saved, task))
                    .map_err(|_| "test receiver closed")?;
                Ok(reply.to_string().into())
            })
        }),
        config: Arc::new(RwLock::new(Config {
            schedules: vec![plan.clone()],
            ..Default::default()
        })),
        slots: Arc::new(tokio::sync::Semaphore::new(1)),
        changes: tokio::sync::broadcast::channel(1).0,
        notices: mpsc::channel(1).0,
        stop: CancellationToken::new(),
    };
    tokio::time::timeout(
        std::time::Duration::from_secs(10),
        worker.run_team(&mut cursor),
    )
    .await
    .unwrap()
    .unwrap();
    let calls: Vec<_> = std::iter::from_fn(|| receive.try_recv().ok()).collect();
    assert_eq!(calls.len(), 5);
    for (i, (saved, task)) in calls.iter().enumerate() {
        assert_eq!(saved.attempts, 4 + i as u64);
        let turns = &saved.team.as_ref().unwrap().turns;
        assert_eq!(turns.len(), i + 1);
        assert!(turns[i].settled.is_none());
        assert!(turns[..i].iter().all(|t| t.settled.is_some()));
        assert!(task.meter.is_some());
        assert_eq!(task.role, if i < 3 { "explore" } else { "skill" });
        assert_eq!(task.evidence.is_some(), i == 2);
        assert_eq!(task.prompt.contains(QUESTION), matches!(i, 2 | 3));
    }
    let first = calls[0]
        .0
        .agenda_review(&mut Default::default(), None, &Default::default())
        .unwrap();
    assert_eq!(first["open"], false);
    assert_eq!(first["items"][0]["id"], issue_id);
    assert_eq!(first["items"][0]["decision"], "approved");
    assert_eq!(first["items"][0]["status"], "active");
    assert!(
        calls[2].1.prompt.contains("Compiler changed")
            && calls[2].1.prompt.contains("Cargo changed")
    );
    assert!(calls[3].1.prompt.contains("Both shipped in version 1.90"));
    assert!(calls[4].1.prompt.contains("Both shipped in version 1.90"));

    ledger::recover(&db).await.unwrap();
    let row = Cursor::load(&db, &plan).await.unwrap().record;
    assert_eq!(json!(row), json!(cursor.record));
    assert_eq!(row.attempts, 8);
    assert!(row.finished(&plan) && row.next_due.is_none() && !row.running());
    let view = show(&row, &plan);
    let team = &view["team"];
    assert_eq!(team["remaining"], 0);
    assert_eq!(team["cycle_remaining"], 0);
    assert_eq!(team["cycles_completed"], 2);
    assert_eq!(
        team["cycles"][1]["agenda"]["decisions"][&issue_id],
        "approved"
    );
    assert_eq!(team["agenda"]["items"][0]["probes"], 1);
    assert_eq!(team["agenda"]["items"][0]["status"], "resolved");
    assert_eq!(team["agenda"]["items"][0]["result"], "release");
    assert_eq!(team["completion"]["report"], "Both changes confirmed");
    assert_eq!(view["latest_change"]["findings"], json!([result]));
}
