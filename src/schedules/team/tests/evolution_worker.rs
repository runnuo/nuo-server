use super::{
    patrol::{observe, run},
    planning::adaptive,
    *,
};
use crate::schedules::signals::{self, StrategyAction};
use nuo_persistence::config::{Milestone, Strategy};

const ORIGINAL: &str = "Determine the minimum build tool version.";
const ADDED: &str = "Identify the first release supporting both formats.";

fn build_change() -> Value {
    let mut finding = item("b", "Build format changed", "normal");
    finding["url"] = json!("https://build.example.org/releases");
    finding
}

fn assert_applied_once(row: &Record, p: &Schedule) {
    let team = &show(row, p)["team"];
    let policy = &team["policy"]["strategy"];
    assert_eq!(policy["milestones"].as_array().unwrap().len(), 1);
    assert_eq!(policy["milestones"][0]["objective"], ORIGINAL);
    let strategy = &team["strategy"];
    assert_eq!(strategy["max_probes"], 2);
    assert_eq!(strategy["spent"], 0);
    assert_eq!(strategy["remaining"], 2);
    let active = strategy["milestones"].as_array().unwrap();
    assert_eq!(active.len(), 2);
    assert!(active.iter().any(|m| m["objective"] == ORIGINAL));
    assert!(
        active
            .iter()
            .any(|m| m["id"] == "formats" && m["domain"] == "alpha" && m["objective"] == ADDED)
    );
    let review = row.strategy_review(&mut Default::default(), None).unwrap();
    assert_eq!(review["history"].as_array().unwrap().len(), 1);
    assert_eq!(review["history"][0]["cycle"], 1);
    assert_eq!(review["history"][0]["attempt"], 3);
    assert_eq!(review["history"][0]["proposal"]["to"][0]["id"], "formats");
    assert_eq!(review["strategy"]["milestones"], strategy["milestones"]);
}

#[tokio::test]
async fn an_approved_addition_takes_effect_on_the_first_persisted_survey_without_extra_claims() {
    let (_paths, temp) = crate::test_support::sandboxed_paths();
    let db = PersistenceHandle::spawn(temp.path().join("evolution-worker.db"), None);
    let mut p = adaptive(18);
    let policy = p.team.as_mut().unwrap();
    policy.patrol.as_mut().unwrap().runs_per_cycle = 5;
    policy.exploration = Some(Default::default());
    policy.agenda = Some(Default::default());
    policy.strategy = Some(Strategy {
        max_probes: 2,
        milestones: vec![Milestone {
            id: "build".into(),
            domain: "beta".into(),
            objective: ORIGINAL.into(),
            weight: 1,
        }],
        evolution: Some(Default::default()),
    });
    p.validate().unwrap();
    let mut cursor = Cursor::load(&db, &p).await.unwrap();
    let start = Timestamp::now().as_second() - now().as_second() - 300;
    for finding in [
        item("a", "Compiler format changed", "normal"),
        build_change(),
    ] {
        run(&mut cursor.record, &p, start, observe(vec![finding]));
    }
    let revision = json!({
        "action":"add", "from":[], "keys":["a","b"],
        "to":[{"id":"formats","domain":"alpha","objective":ADDED,"weight":2}],
        "rationale":"Both formats need a compatibility date."
    });
    run(
        &mut cursor.record,
        &p,
        start,
        json!({"report":"Two changes","revision":revision}),
    );
    cursor.commit(&db).await.unwrap();

    let reference = {
        let mut ballot = signals::ballot(&p.id).unwrap();
        let mut decisions = Decisions::from(&ballot);
        let view = cursor.record.strategy_review(&mut decisions, None).unwrap();
        assert_eq!(view["open"], true);
        assert_eq!(view["revision"]["status"], "proposed");
        assert_eq!(view["revision"]["proposal"], revision);
        let reference = view["revision"]["reference"].as_str().unwrap();
        let preview = cursor
            .record
            .strategy_review(&mut decisions, Some((reference, StrategyAction::Approve)))
            .unwrap();
        assert_eq!(preview["revision"]["pending"], "approve");
        ballot.save_strategy(decisions.strategy).unwrap();
        reference.to_owned()
    };
    // Approval persists separately until the worker seals the next cycle.
    assert_eq!(
        signals::ballot(&p.id).unwrap().strategy().get(&reference),
        Some(&StrategyAction::Approve)
    );
    let mut cursor = Cursor::load(&db, &p).await.unwrap();
    assert_eq!(cursor.record.attempts, 3);
    assert_eq!(
        show(&cursor.record, &p)["team"]["strategy"]["milestones"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    let (send, mut receive) = mpsc::unbounded_channel();
    let storage = db.clone();
    let worker = schedules::Worker {
        db: db.clone(),
        plan: p.clone(),
        execute: Arc::new(move |task, _| {
            let storage = storage.clone();
            let send = send.clone();
            Box::pin(async move {
                let saved = Cursor::load(&storage, &task.plan).await?.record;
                let turn = saved
                    .team
                    .as_ref()
                    .and_then(|s| s.turns.last())
                    .ok_or("missing claim")?;
                let reply = match &turn.work {
                    Work::Survey { domain } if domain == "alpha" => observe(vec![item(
                        "c",
                        "Compiler supports format conversion",
                        "normal",
                    )]),
                    Work::Survey { domain } if domain == "beta" => observe(vec![build_change()]),
                    Work::Synthesize => json!({
                        "report":"Compatibility needs review",
                        "agenda":[{"question":"Which release supports both formats?", "keys":["b","c"], "milestone":"formats"}]
                    }),
                    _ => return Err("unexpected additional work".into()),
                };
                send.send((saved, task.prompt))
                    .map_err(|_| "test receiver closed")?;
                Ok(reply.to_string().into())
            })
        }),
        config: Arc::new(RwLock::new(Config {
            schedules: vec![p.clone()],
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
    assert_eq!(calls.len(), 3);
    for (i, (saved, prompt)) in calls.iter().enumerate() {
        assert_eq!(saved.attempts, 4 + i as u64);
        assert!(saved.running());
        assert_applied_once(saved, &p);
        assert_eq!(prompt.contains(ADDED), i != 1);
        assert_eq!(prompt.contains(ORIGINAL), i != 0);
    }
    assert!(calls[0].1.contains(r#"domain "alpha""#));
    assert!(calls[1].1.contains(r#"domain "beta""#));

    ledger::recover(&db).await.unwrap();
    let row = Cursor::load(&db, &p).await.unwrap().record;
    assert_eq!(json!(row), json!(cursor.record));
    assert_applied_once(&row, &p);
    assert_eq!(row.attempts, 6);
    let result = show(&row, &p);
    let team = &result["team"];
    assert_eq!(team["cycles_completed"], 2);
    assert_eq!(team["remaining"], 12);
    assert_eq!(team["agenda"]["items"][0]["status"], "proposed");
    assert_eq!(team["agenda"]["items"][0]["milestone"], "formats");
    assert_eq!(team["agenda"]["items"][0]["keys"], json!(["b", "c"]));
    assert_eq!(
        result["latest_change"]["findings"],
        json!([item("c", "Compiler supports format conversion", "normal")])
    );
    assert!(
        row.strategy_review(
            &mut Default::default(),
            Some((&reference, StrategyAction::Approve))
        )
        .is_err()
    );

    // Restore the exact first-claim snapshot in a separate database as if
    // the daemon had stopped before the first survey could reply.
    let interrupted = PersistenceHandle::spawn(temp.path().join("interrupted.db"), None);
    let mut snapshot = Cursor::load(&interrupted, &p).await.unwrap();
    snapshot.record = restored(&calls[0].0);
    snapshot.commit(&interrupted).await.unwrap();
    for _ in 0..2 {
        ledger::recover(&interrupted).await.unwrap();
        let row = Cursor::load(&interrupted, &p).await.unwrap().record;
        assert!(!row.running());
        assert_eq!(row.attempts, 4);
        assert_eq!(
            pending(&row),
            Work::Survey {
                domain: "beta".into()
            }
        );
        assert_applied_once(&row, &p);
    }
}
