use super::{
    patrol::{at, observe, report, run},
    planning::adaptive,
    *,
};
use crate::schedules::signals::{AgendaAction, AgendaVotes};
use nuo_persistence::config::{Agenda, Milestone, Strategy};

fn strategy(max_probes: u32) -> Schedule {
    let mut p = adaptive(70);
    let team = p.team.as_mut().unwrap();
    let patrol = team.patrol.as_mut().unwrap();
    patrol.runs_per_cycle = 5;
    patrol.recheck_after_secs = 86_400;
    team.exploration = Some(Default::default());
    team.agenda = Some(Agenda {
        auto_start: true,
        lifetime_cycles: 2,
        max_probes: 2,
    });
    team.strategy = Some(Strategy {
        evolution: None,
        max_probes,
        milestones: vec![Milestone {
            id: "release".into(),
            domain: "alpha".into(),
            objective: "Identify the release that shipped both features.".into(),
            weight: 1,
        }],
    });
    p.validate().unwrap();
    p
}

fn propose(row: &mut Record, p: &Schedule, t: i64, keys: [&str; 2]) {
    let [a, b] = keys;
    let first = item(a, &format!("Feature {a} shipped"), "normal");
    let mut second = item(b, &format!("Feature {b} shipped"), "normal");
    second["url"] = json!(format!("https://build.example.org/{b}"));
    run(row, p, t, observe(vec![first.clone()]));
    run(row, p, t, observe(vec![first, second]));
    assert_eq!(pending(row), Work::Synthesize);
    run(
        row,
        p,
        t,
        json!({"report":"Release unknown","agenda":[{
            "question":"Which release included both features?","keys":keys,"milestone":"release"
        }]}),
    );
}

fn surveys(row: &mut Record, p: &Schedule, t: i64) {
    for _ in 0..2 {
        run(row, p, t, observe(vec![]));
    }
}

#[tokio::test]
async fn recovery_charges_a_lost_probe_or_review_once_without_issuing_more_work_or_credit() {
    for review in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let db = PersistenceHandle::spawn(dir.path().join("strategy.db"), None);
        let p = strategy(1);
        let t = Timestamp::now().as_second() - now().as_second() - 300;
        let mut cursor = Cursor::load(&db, &p).await.unwrap();
        let row = &mut cursor.record;
        propose(row, &p, t, ["a", "b"]);
        surveys(row, &p, t + 240);
        assert!(matches!(pending(row), Work::Explore { issue: Some(_), .. }));
        if review {
            run(
                row,
                &p,
                t + 240,
                json!({"findings":[item("answer","Both shipped in 1.9","high")]}),
            );
            assert!(matches!(pending(row), Work::VerifyDiscovery { .. }));
        }
        let (_, request) = row.claim_team(&p, at(t + 240)).unwrap();
        assert_eq!(request.evidence.is_none(), review);
        let attempts = if review { 7 } else { 6 };
        assert_eq!(row.attempts, attempts);
        cursor.commit(&db).await.unwrap();
        drop(cursor);

        let in_flight = Cursor::load(&db, &p).await.unwrap().record;
        let strategy = &show(&in_flight, &p)["team"]["strategy"];
        assert_eq!(strategy["spent"], 1);
        assert_eq!(strategy["remaining"], 0);
        assert_eq!(strategy["milestones"][0]["status"], "investigating");
        ledger::recover(&db).await.unwrap();
        let recovered = Cursor::load(&db, &p).await.unwrap().record;
        ledger::recover(&db).await.unwrap();
        let mut cursor = Cursor::load(&db, &p).await.unwrap();
        let row = &mut cursor.record;
        assert_eq!(json!(row), json!(recovered));
        assert!(!row.running());
        assert_eq!(row.attempts, attempts);
        let last = row.team.as_ref().unwrap().turns.last().unwrap();
        assert_eq!(last.settled.as_ref().unwrap().outcome, Outcome::Interrupted);
        assert_eq!(pending(row), Work::Synthesize);
        let resumed = Timestamp::now().as_second() - now().as_second() + 1;
        report(row, &p, resumed);
        let v = show(row, &p);
        let team = &v["team"];
        assert_eq!(team["strategy"]["spent"], 1);
        assert_eq!(team["strategy"]["action"], "stop");
        assert_eq!(team["cycles"][0]["agenda"]["strategy"]["spent"], 1);
        assert_eq!(team["strategy"]["milestones"][0]["gap"], "unconfirmed");
        assert_eq!(
            team["exploration"]["latest"]["outcome"],
            if review { "unconfirmed" } else { "failed" }
        );
        assert!(team["knowledge"]["answer"].is_null());
        assert!(!v["latest_change"].to_string().contains("Both shipped"));
        cursor.commit(&db).await.unwrap();

        // The next claim folds the interrupted cycle into the checkpoint.
        let mut cursor = Cursor::load(&db, &p).await.unwrap();
        surveys(&mut cursor.record, &p, resumed + 240);
        assert_eq!(pending(&cursor.record), Work::Synthesize);
        cursor.commit(&db).await.unwrap();
        let row = Cursor::load(&db, &p).await.unwrap().record;
        assert_eq!(row.attempts, attempts + 3);
        let charges = &json!(row)["team"]["archive"]["investments"];
        assert_eq!(charges.as_array().unwrap().len(), 1);
        assert_eq!(charges[0]["cycle"], 2);
        assert_eq!(charges[0]["milestone"], "release");
        assert!(charges[0]["answer"].is_null());
    }
}

fn fail_claim(row: &mut Record, p: &Schedule, t: i64) {
    let (index, _) = row.claim_team(p, at(t)).unwrap();
    row.finish_team(
        index,
        at(t),
        Outcome::Failed,
        "Provider unavailable".into(),
        Some(Usage::default()),
    )
    .unwrap();
    *row = restored(row);
}

#[test]
fn an_expired_approval_and_an_evicted_receipt_cannot_reset_the_lifetime_cap() {
    let p = strategy(2);
    let mut row = Record::new(&p, now());
    let start = Timestamp::now().as_second() - now().as_second() - 4_000;
    let cycle = |n: i64| start + 240 * (n - 1);
    propose(&mut row, &p, start, ["a", "b"]);
    let mut votes = AgendaVotes::new();
    let initial = row
        .agenda_review(&mut votes, None, &Default::default())
        .unwrap();
    let issue = &initial["items"][0];
    let reference = issue["reference"].as_str().unwrap();
    let approval = Some((reference, AgendaAction::Approve));
    row.agenda_review(&mut votes, approval, &Default::default())
        .unwrap();
    let (index, _) = row
        .allocate(
            &p,
            at(cycle(2)),
            &Default::default(),
            &Default::default(),
            &votes,
            &[],
        )
        .unwrap();
    row.finish_team(
        index,
        at(cycle(2)),
        Outcome::Succeeded,
        observe(vec![]).to_string(),
        Some(Usage::default()),
    )
    .unwrap();
    run(&mut row, &p, cycle(2), observe(vec![]));
    assert_eq!(
        show(&row, &p)["team"]["agenda"]["items"][0]["decision"],
        "approved"
    );
    assert!(matches!(
        pending(&row),
        Work::Explore { issue: Some(_), .. }
    ));
    fail_claim(&mut row, &p, cycle(2));
    report(&mut row, &p, cycle(2));

    // A failed survey closes the last opportunity to retry this question.
    fail_claim(&mut row, &p, cycle(3));
    run(&mut row, &p, cycle(3), observe(vec![]));
    report(&mut row, &p, cycle(3));
    assert_eq!(
        show(&row, &p)["team"]["agenda"]["items"][0]["status"],
        "expired"
    );
    for n in 4..=12 {
        surveys(&mut row, &p, cycle(n));
        report(&mut row, &p, cycle(n));
    }
    assert_eq!(show(&row, &p)["team"]["agenda"]["items"], json!([]));
    assert!(
        row.agenda_review(&mut votes, approval, &Default::default())
            .is_err()
    );

    // Fresh support can fund one more question after rollover. Both the
    // original request and its receipt have left the durable cycle window.
    propose(&mut row, &p, cycle(13), ["c", "d"]);
    let raw = json!(row);
    let archive = &raw["team"]["archive"];
    assert_eq!(archive["cycles"].as_array().unwrap().len(), ledger::HISTORY);
    assert_eq!(archive["cycles"][ledger::HISTORY - 1]["number"], 3);
    assert_eq!(
        archive["investments"],
        json!([{"cycle":2,"issue":issue["id"],"milestone":"release"}])
    );
    let strategy = &show(&row, &p)["team"]["strategy"];
    assert_eq!(strategy["spent"], 1);
    assert_eq!(strategy["remaining"], 1);
    for (path, change) in [
        ("/team/archive/investments", json!([])),
        ("/team/archive/investments/0/issue", json!("0".repeat(64))),
        ("/team/archive/cycles/0/agenda/strategy/spent", json!(0)),
        (
            "/team/archive/cycles/0/agenda/strategy/fingerprint",
            json!("0".repeat(64)),
        ),
    ] {
        let mut forged = raw.clone();
        *forged.pointer_mut(path).unwrap() = change;
        assert!(
            Record::parse(&format!("{}{}", ledger::PREFIX, p.id), &forged.to_string()).is_err(),
            "{path}"
        );
    }
    row = restored(&row);
    surveys(&mut row, &p, cycle(14));
    assert!(matches!(
        pending(&row),
        Work::Explore { issue: Some(_), .. }
    ));
    run(&mut row, &p, cycle(14), json!({"findings":[]}));
    report(&mut row, &p, cycle(14));
    propose(&mut row, &p, cycle(15), ["e", "f"]);
    let view = show(&row, &p);
    let team = &view["team"];
    assert_eq!(team["cycles"][0]["agenda"]["dismissed"], 1);
    assert_eq!(team["strategy"]["spent"], 2);
    assert_eq!(team["strategy"]["remaining"], 0);
    assert_eq!(team["strategy"]["action"], "stop");
    assert_eq!(team["strategy"]["milestones"][0]["accept_proposals"], false);
    assert_eq!(row.attempts, 15 * 3 + 2);
}
