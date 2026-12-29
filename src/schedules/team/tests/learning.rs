use super::{
    patrol::{at, observe, report, run},
    planning::adaptive,
    *,
};
use crate::schedules::signals::{self, Rating, Ratings};
use nuo_persistence::config::{Exploration, Governance};

fn learning(max: u32) -> Schedule {
    let mut plan = adaptive(max);
    let patrol = plan.team.as_mut().unwrap().patrol.as_mut().unwrap();
    patrol.planning.as_mut().unwrap().learning = true;
    plan.validate().unwrap();
    plan
}

fn source(key: &str, text: &str, host: &str) -> Value {
    let mut f = item(key, text, "normal");
    f["url"] = json!(format!("https://{host}/{key}"));
    f
}

fn initial(row: &mut Record, p: &Schedule, t: i64, items: Vec<Value>) {
    run(row, p, t, observe(items));
    run(row, p, t, observe(vec![]));
    report(row, p, t);
}

fn reference(row: &Record, key: &str) -> String {
    let list = row.learning_feedback(&mut Ratings::new(), None).unwrap();
    list["findings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["key"] == key)
        .unwrap()["reference"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn rate(row: &Record, ratings: &mut Ratings, key: &str, rating: Rating) {
    let id = reference(row, key);
    row.learning_feedback(ratings, Some((&id, rating))).unwrap();
}

fn rollover(row: &mut Record, p: &Schedule, t: i64, ratings: &Ratings, answer: Value) -> String {
    let (i, dispatch) = row
        .claim_with_inputs(p, at(t), &Default::default(), ratings, &[])
        .unwrap();
    assert_eq!(i, 0);
    *row = restored(row);
    row.finish_team(
        i,
        at(t),
        Outcome::Succeeded,
        answer.to_string(),
        Some(Usage::default()),
    )
    .unwrap();
    *row = restored(row);
    dispatch.prompt
}

#[test]
fn opt_in_and_full_references_keep_feedback_scoped_to_one_plan_and_boundary() {
    let disabled = adaptive(14);
    let mut row = Record::new(&disabled, now());
    let f = item("a", "Same claim", "normal");
    initial(&mut row, &disabled, 0, vec![f.clone()]);
    let mut ratings = Ratings::new();
    assert!(row.learning_feedback(&mut ratings, None).is_err());
    assert!(show(&row, &disabled)["team"].get("learning").is_none());
    let p = learning(14);
    assert!(!row.matches(&p));
    let mut row = Record::new(&p, now());
    initial(&mut row, &p, 0, vec![f.clone()]);
    let id = reference(&row, "a");
    let mut other = p.clone();
    other.prompt.push_str(" unrelated");
    let mut unrelated = Record::new(&other, now());
    initial(&mut unrelated, &other, 0, vec![f.clone()]);
    assert_ne!(id, reference(&unrelated, "a"));
    rate(&row, &mut ratings, "a", Rating::Useful);
    let prompt = rollover(&mut row, &p, 240, &ratings, observe(vec![f.clone()]));
    assert!(prompt.contains("prioritize checking"));
    assert!(
        row.learning_feedback(&mut ratings, Some((&id, Rating::Clear)))
            .is_err()
    );
    run(&mut row, &p, 240, observe(vec![]));
    report(&mut row, &p, 240);
    assert_ne!(id, reference(&row, "a"));
    assert!(
        row.learning_feedback(&mut ratings, Some((&id, Rating::Clear)))
            .is_err()
    );
    assert_eq!(
        show(&row, &p)["team"]["learning"]["ratings"],
        json!({"a":"useful"})
    );
    rate(&row, &mut ratings, "a", Rating::Clear);
    ratings.insert(id, Rating::Irrelevant);
    rollover(&mut row, &p, 480, &ratings, observe(vec![]));
    assert_eq!(show(&row, &p)["team"]["learning"]["ratings"], json!({}));
}

#[test]
fn preference_prioritizes_optional_work_and_is_invalidated_by_correction() {
    let p = learning(18);
    let mut row = Record::new(&p, now());
    let first = item("a", "First", "high");
    let second = item("b", "Second", "low");
    initial(&mut row, &p, 0, vec![first.clone(), second.clone()]);
    let mut ratings = Ratings::new();
    rate(&row, &mut ratings, "a", Rating::Irrelevant);
    rate(&row, &mut ratings, "b", Rating::Useful);
    let prompt = rollover(
        &mut row,
        &p,
        240,
        &ratings,
        json!({"findings":[first,second],"leads":[{"key":"a","domain":"beta"},{"key":"b","domain":"beta"}]}),
    );
    assert!(prompt.contains(r#"{"key":"b"}"#));
    run(&mut row, &p, 240, observe(vec![]));
    assert!(matches!(pending(&row),Work::Follow{key,..} if key=="b"));
    let view = show(&row, &p);
    assert_eq!(view["team"]["board"]["b"]["adjustment"], 3);
    assert_eq!(view["team"]["board"]["a"]["adjustment"], -3);
    run(&mut row, &p, 240, json!({"findings":[]}));
    report(&mut row, &p, 240);
    let updated = item("b", "Corrected", "normal");
    run(&mut row, &p, 480, observe(vec![updated.clone()]));
    run(&mut row, &p, 480, observe(vec![]));
    assert_eq!(pending(&row), Work::Verify { key: "b".into() });
    run(&mut row, &p, 480, json!({"findings":[updated]}));
    report(&mut row, &p, 480);
    let view = show(&row, &p);
    assert_eq!(
        view["team"]["learning"]["ratings"],
        json!({"a":"irrelevant"})
    );
    assert_eq!(
        view["team"]["knowledge"]["b"]["previous"]["summary"],
        "Second"
    );
    assert_eq!(view["team"]["knowledge"]["b"]["current"], updated);
}

#[test]
fn disputed_blocks_distribution_and_an_inconclusive_check_requires_another_review() {
    let p = learning(18);
    let mut row = Record::new(&p, now());
    let old = source("a", "Initial statement", "old.test");
    initial(&mut row, &p, 0, vec![old.clone()]);
    let mut ratings = Ratings::new();
    rate(&row, &mut ratings, "a", Rating::Disputed);
    rollover(&mut row, &p, 240, &ratings, observe(vec![old]));
    let mut update = row.latest_change.clone().unwrap();
    row.team
        .as_ref()
        .unwrap()
        .filter_change(&mut update, at(240));
    assert!(update.findings.is_empty());
    run(&mut row, &p, 240, observe(vec![]));
    assert_eq!(pending(&row), Work::Verify { key: "a".into() });
    let mut corrupt = json!(&row);
    corrupt["team"]["archive"]["cycles"][0]["feedback"]["a"]["version"] = json!("0".repeat(64));
    assert!(Record::parse("schedule:v1:research", &corrupt.to_string()).is_err());
    run(&mut row, &p, 240, json!({"findings":[]}));
    report(&mut row, &p, 240);
    let view = show(&row, &p);
    assert_eq!(view["team"]["knowledge"]["a"]["needs_review"], true);
    assert_eq!(view["team"]["learning"]["ratings"]["a"], "disputed");
    assert_eq!(view["team"]["learning"]["sources"]["hosts"], json!({}));
    for _ in 0..2 {
        run(&mut row, &p, 480, observe(vec![]));
    }
    assert_eq!(pending(&row), Work::Verify { key: "a".into() });
    let new = source("a", "Correction", "new.test");
    run(&mut row, &p, 480, json!({"findings":[new]}));
    report(&mut row, &p, 480);
    let view = show(&row, &p);
    assert_eq!(view["latest_change"]["findings"], json!([new]));
    assert_eq!(view["team"]["learning"]["ratings"], json!({}));
    assert_eq!(
        view["team"]["learning"]["sources"]["hosts"]["old.test"]["corrected"],
        1
    );
    assert_eq!(
        view["team"]["learning"]["sources"]["hosts"]["old.test"]["score"],
        0
    );
    assert_eq!(row.alerts.len(), 3);
    assert!(row.alerts[1].findings.is_empty());
}

#[test]
fn repeated_independent_checks_break_ties_without_selecting_the_truth() {
    let p = learning(16);
    let mut row = Record::new(&p, now());
    for cycle in 0..2 {
        let t = cycle * 240;
        let key = format!("claim-{cycle}");
        let right = source(&key, "Supported", "good.test");
        let wrong = source(&key, "Rejected", "bad.test");
        run(&mut row, &p, t, observe(vec![right.clone()]));
        run(&mut row, &p, t, observe(vec![wrong]));
        run(&mut row, &p, t, json!({"findings":[right]}));
        report(&mut row, &p, t);
    }
    let v = show(&row, &p);
    let hosts = &v["team"]["learning"]["sources"]["hosts"];
    assert_eq!(hosts["good.test"]["score"], 1);
    assert_eq!(hosts["bad.test"]["score"], -1);
    let a = source("a", "Check A", "bad.test");
    let z = source("z", "Check Z", "good.test");
    run(
        &mut row,
        &p,
        480,
        json!({"findings":[a,z],"leads":[{"key":"a","domain":"alpha"},{"key":"z","domain":"alpha"}]}),
    );
    run(&mut row, &p, 480, observe(vec![]));
    assert!(matches!(pending(&row),Work::Follow{key,..} if key=="z"));
    let view = show(&row, &p);
    assert_eq!(view["team"]["board"]["a"]["conclusion"], a);
    assert_eq!(view["team"]["board"]["z"]["conclusion"], z);
}

fn exploring() -> Schedule {
    let mut plan = learning(180);
    let team = plan.team.as_mut().unwrap();
    team.exploration = Some(Exploration {
        publish_verified: true,
        ..Default::default()
    });
    let patrol = team.patrol.as_mut().unwrap();
    patrol.runs_per_cycle = 5;
    patrol.recheck_after_secs = 50000;
    plan.validate().unwrap();
    plan
}

#[test]
fn direction_credit_tracks_later_corrections_and_ages_out_after_thirty_two_cycles() {
    let p = exploring();
    let start = Timestamp::now().as_second() - now().as_second() - 8500;
    let mut row = Record::new(&p, now());
    let base = source("base", "Seed", "seed.test");
    let discovery = source("new", "Early conclusion", "evidence.test");
    for _ in 0..2 {
        run(&mut row, &p, start, observe(vec![base.clone()]));
    }
    for _ in 0..2 {
        run(&mut row, &p, start, json!({"findings":[discovery]}));
    }
    report(&mut row, &p, start);
    let view = show(&row, &p);
    let topic = view["team"]["cycles"][0]["exploration"]["seed"]["summary_sha256"]
        .as_str()
        .unwrap();
    let perf = &view["team"]["learning"]["directions"][topic];
    assert_eq!(perf["score"], 1);
    assert_eq!(perf["retained"], 1);
    assert_eq!(
        crate::schedules::team::exploration::exports(&row, at(start)).len(),
        1
    );
    let snapshot = row.team.as_ref().unwrap().closed().unwrap().0;
    assert_eq!(
        snapshot.direction_weight(topic, at(start + 49999), 50000),
        1
    );
    assert_eq!(
        snapshot.direction_weight(topic, at(start + 50000), 50000),
        -1
    );
    let mut ratings = Ratings::new();
    rate(&row, &mut ratings, "new", Rating::Disputed);
    rollover(&mut row, &p, start + 240, &ratings, observe(vec![]));
    let mut broken = json!(&row);
    broken["team"]["archive"]["learning"]["trials"][0]["topic"] = json!("0".repeat(64));
    assert!(Record::parse("schedule:v1:research", &broken.to_string()).is_err());
    assert!(crate::schedules::team::exploration::exports(&row, at(start + 240)).is_empty());
    run(&mut row, &p, start + 240, observe(vec![]));
    run(
        &mut row,
        &p,
        start + 240,
        json!({"findings":[source("new","Amended conclusion","other.test")]}),
    );
    report(&mut row, &p, start + 240);
    let view = show(&row, &p);
    let perf = &view["team"]["learning"]["directions"][topic];
    assert_eq!(perf["verified"], 1);
    assert_eq!(perf["retained"], 0);
    assert_eq!(perf["score"], -1);
    for cycle in 2..33 {
        let t = start + cycle * 240;
        if cycle == 2 {
            run(&mut row, &p, t, observe(vec![discovery.clone()]));
            run(&mut row, &p, t, observe(vec![]));
            run(&mut row, &p, t, json!({"findings":[discovery]}));
            report(&mut row, &p, t);
            let view = show(&row, &p);
            assert_eq!(view["team"]["knowledge"]["new"]["current"], discovery);
            assert_eq!(view["team"]["learning"]["directions"][topic]["retained"], 0);
            continue;
        }
        run(
            &mut row,
            &p,
            t,
            json!({"findings":[base],"leads":[{"key":"base","domain":"alpha"}]}),
        );
        run(&mut row, &p, t, observe(vec![]));
        run(&mut row, &p, t, json!({"findings":[]}));
        report(&mut row, &p, t);
        let view = show(&row, &p);
        assert_eq!(
            view["team"]["learning"]["directions"][topic].is_object(),
            cycle < 32
        );
        if cycle == 14 {
            assert!(view["team"]["exploration"]["latest"].is_null());
        }
    }
}

#[test]
fn learning_ranks_exploration_within_its_budget_and_keeps_explicit_governance_separate() {
    let p = exploring();
    let mut row = Record::new(&p, now());
    let one = item("a", "First topic", "high");
    let two = item("b", "Preferred topic", "low");
    // An ordinary lead leaves too little room to explore in the first cycle.
    run(
        &mut row,
        &p,
        0,
        json!({"findings":[one,two],"leads":[{"key":"a","domain":"alpha"}]}),
    );
    run(&mut row, &p, 0, observe(vec![]));
    run(&mut row, &p, 0, json!({"findings":[]}));
    report(&mut row, &p, 0);
    let mut ratings = Ratings::new();
    rate(&row, &mut ratings, "b", Rating::Useful);
    rollover(&mut row, &p, 240, &ratings, observe(vec![]));
    run(&mut row, &p, 240, observe(vec![]));
    let prompt = run(&mut row, &p, 240, json!({"findings":[]}));
    assert!(prompt.contains("Preferred topic") && !prompt.contains("First topic"));
    report(&mut row, &p, 240);
    assert_eq!(row.attempts, 8);
    let view = show(&row, &p);
    assert_eq!(view["team"]["exploration"]["latest"]["seed"]["key"], "b");
    assert_eq!(view["team"]["governance"], Value::Null);
}

#[test]
fn an_owner_challenge_cannot_auto_admit_a_scout_through_the_same_boundary() {
    let mut p = learning(16);
    p.team.as_mut().unwrap().governance = Some(Governance {
        candidates: vec![Scout {
            domain: "gamma".into(),
            role: "explore".into(),
        }],
        auto_add: vec!["gamma".into()],
    });
    p.validate().unwrap();
    let mut row = Record::new(&p, now());
    let t = Timestamp::now().as_second() - now().as_second() - 300;
    let fact = item("release", "Release notes", "high");
    for _ in 0..2 {
        run(&mut row, &p, t, observe(vec![fact.clone()]));
    }
    run(
        &mut row,
        &p,
        t,
        json!({"report":"Coverage","proposals":[{"action":"add","domain":"gamma","key":"release","rationale":"Check migration"}]}),
    );
    let mut votes = signals::Votes::new();
    let mut ratings = Ratings::new();
    let before = row
        .governance_review_with_ratings(&mut votes, None, &ratings)
        .unwrap();
    assert_eq!(before["next_roster"].as_array().unwrap().len(), 3);
    rate(&row, &mut ratings, "release", Rating::Disputed);
    let after = row
        .governance_review_with_ratings(&mut votes, None, &ratings)
        .unwrap();
    assert_eq!(after["next_roster"].as_array().unwrap().len(), 2);
    rollover(&mut row, &p, t + 240, &ratings, observe(vec![]));
    assert_eq!(row.team.as_ref().unwrap().scouts().len(), 2);
    let mut broken = json!(&row);
    broken["team"]["archive"]["cycles"][0]["feedback"] = json!({});
    assert!(Record::parse("schedule:v1:research", &broken.to_string()).is_err());
}

#[tokio::test]
async fn worker_seals_feedback_once_and_commits_a_reviewed_correction_in_existing_slots() {
    let (_paths, temp) = crate::test_support::sandboxed_paths();
    let db = PersistenceHandle::spawn(temp.path().join("learning.db"), None);
    let p = learning(9);
    let t = Timestamp::now().as_second() - now().as_second() - 300;
    let mut cursor = Cursor::load(&db, &p).await.unwrap();
    initial(
        &mut cursor.record,
        &p,
        t,
        vec![item("old", "Prior report", "normal")],
    );
    cursor.commit(&db).await.unwrap();
    let mut ratings = Ratings::new();
    rate(&cursor.record, &mut ratings, "old", Rating::Disputed);
    signals::ballot(&p.id)
        .unwrap()
        .save_ratings(ratings)
        .unwrap();
    let corrected = source("old", "Corrected report", "correction.test");
    let answer = corrected.clone();
    let worker = schedules::Worker {
        db: db.clone(),
        plan: p.clone(),
        execute: Arc::new(move |task, _| {
            let answer = answer.clone();
            Box::pin(async move {
                let reply = if task.role == "explore" {
                    observe(vec![])
                } else if task.prompt.contains("Independently check") {
                    assert!(task.prompt.contains("Prior report"));
                    json!({"findings":[answer]})
                } else {
                    assert!(task.prompt.contains("Corrected report"));
                    json!({"report":"Correction recorded"})
                };
                Ok(reply.to_string().into())
            })
        }),
        config: Arc::new(RwLock::new(Config {
            schedules: vec![p.clone()],
            ..Default::default()
        })),
        slots: Arc::new(tokio::sync::Semaphore::new(2)),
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
    ledger::recover(&db).await.unwrap();
    let row = Cursor::load(&db, &p).await.unwrap().record;
    let view = show(&row, &p);
    assert_eq!(row.attempts, 7);
    assert_eq!(view["team"]["learning"]["ratings"], json!({}));
    assert_eq!(view["team"]["knowledge"]["old"]["current"], corrected);
    assert_eq!(view["team"]["completion"]["report"], "Correction recorded");
    assert_eq!(
        view["team"]["cycles"][1]["feedback"]["old"]["rating"],
        "disputed"
    );
    assert_eq!(view["latest_change"]["findings"], json!([corrected]));
}

#[tokio::test]
async fn a_queued_change_loses_eligibility_at_the_first_claim_even_before_the_recheck() {
    let dir = tempfile::tempdir().unwrap();
    let db = PersistenceHandle::spawn(dir.path().join("change.db"), None);
    let p = learning(12);
    let t = Timestamp::now().as_second() - now().as_second() - 300;
    let mut cursor = Cursor::load(&db, &p).await.unwrap();
    initial(
        &mut cursor.record,
        &p,
        t,
        vec![item("key", "Earlier evidence", "normal")],
    );
    cursor.commit(&db).await.unwrap();
    let target:Schedule=serde_json::from_value(json!({
        "id":"subscriber","session":"parent","role":"skill","prompt":"Verify changes","on_change":"research"
    })).unwrap();
    target.validate().unwrap();
    let worker = schedules::Worker {
        db: db.clone(),
        plan: target.clone(),
        execute: Arc::new(|_, _| panic!("revoked evidence must not be delivered")),
        slots: Arc::new(tokio::sync::Semaphore::new(1)),
        changes: tokio::sync::broadcast::channel(1).0,
        notices: mpsc::channel(1).0,
        stop: CancellationToken::new(),
        config: Arc::new(RwLock::new(Config {
            schedules: vec![p.clone(), target.clone()],
            ..Default::default()
        })),
    };
    let downstream = Record::new(&target, at(t));
    let event = worker.pending_event(&downstream).await.unwrap().unwrap();
    let mut dispatch = Dispatch::new(&target);
    dispatch.evidence = event.guard;
    let guard = dispatch.evidence.as_ref().unwrap();
    let mut ratings = Ratings::new();
    rate(&cursor.record, &mut ratings, "key", Rating::Disputed);
    assert!(guard.current(&worker.config, &db, &target).await);
    cursor
        .record
        .claim_with_inputs(&p, at(t + 240), &Default::default(), &ratings, &[])
        .unwrap();
    cursor.commit(&db).await.unwrap();
    assert!(cursor.record.running());
    assert_eq!(cursor.record.latest_change.as_ref().unwrap().attempt, 3);
    assert!(worker.pending_event(&downstream).await.unwrap().is_none());
    assert!(!guard.current(&worker.config, &db, &target).await);
    assert_eq!(worker.execute_claim(dispatch).await.0, Outcome::Cancelled);
}
