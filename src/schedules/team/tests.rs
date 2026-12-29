use super::*;
use crate::schedules::{
    self,
    ledger::{self, Cursor},
    view,
};
use nuo_persistence::{
    config::{Config, Scout},
    db::PersistenceHandle,
};
use std::sync::Arc;
use tokio::sync::{RwLock, mpsc};
use tokio_util::sync::CancellationToken;

fn now() -> Timestamp {
    Timestamp::from_second(123).unwrap()
}

fn plan(budget: u32) -> Schedule {
    let plan: Schedule = serde_json::from_value(json!({
        "id":"research","session":"parent","role":"skill","prompt":"owner objective",
        "team":{"scouts":[{"domain":"alpha","role":"explore"},{"domain":"beta","role":"explore"}]},
        "max_runs":budget,"tracking":{"notify":"all"}
    }))
    .unwrap();
    plan.validate().unwrap();
    plan
}

fn item(key: &str, summary: &str, priority: &str) -> Value {
    json!({"key":key,"summary":summary,"priority":priority,"url":format!("https://example.org/{key}")})
}

fn survey(domain: &str) -> String {
    json!({
        "findings":[item("a","common","high"),item("b","another","low")],
        "leads":[{"domain":domain,"key":"a"},{"domain":domain,"key":"b"}]
    })
    .to_string()
}

fn restored(row: &Record) -> Record {
    Record::parse(
        &format!("{}{}", ledger::PREFIX, row.id),
        &serde_json::to_string(row).unwrap(),
    )
    .unwrap()
}

fn finish(row: &mut Record, index: usize, answer: String) {
    row.finish_team(index, now(), Outcome::Succeeded, answer, None)
        .unwrap();
    *row = restored(row);
}

fn pending(row: &Record) -> Work {
    let team = row.team.as_ref().unwrap();
    team.next(&team.turns).unwrap()
}

fn show(row: &Record, p: &Schedule) -> Value {
    let cfg = Config {
        schedules: vec![p.clone()],
        ..Default::default()
    };
    view::project(
        &cfg,
        vec![(
            format!("{}{}", ledger::PREFIX, p.id),
            serde_json::to_string(row).unwrap(),
        )],
        Some(&p.id),
    )
    .unwrap()
}

fn first_wave(p: &Schedule) -> Record {
    let mut row = Record::new(p, now());
    for i in 0..2 {
        let (index, req) = row.claim_team(p, now()).unwrap();
        assert_eq!(index, i);
        assert_eq!(req.role, "explore");
        row = restored(&row);
    }
    assert!(row.claim_team(p, now()).is_err());
    assert!(row.claim(p, now()).is_err());
    row
}

#[test]
fn replies_in_any_order_produce_the_same_fair_allocation_and_one_terminal_batch() {
    let p = plan(8);
    let mut snapshots = Vec::new();
    for order in [[0, 1], [1, 0]] {
        let mut row = first_wave(&p);
        for index in order {
            finish(&mut row, index, survey(["beta", "alpha"][index]));
        }
        for (index, key, domain) in [(2, "a", "alpha"), (3, "b", "beta")] {
            assert_eq!(
                pending(&row),
                Work::Follow {
                    domain: domain.into(),
                    key: key.into()
                }
            );
            let (n, req) = row.claim_team(&p, now()).unwrap();
            assert_eq!(n, index);
            assert_eq!(req.role, "explore");
            assert_eq!(req.prompt.matches("https://example.org/").count(), 1);
            finish(&mut row, index, r#"{"findings":[]}"#.into());
            assert!(row.alerts.is_empty() && row.latest_change.is_none());
        }
        assert_eq!(pending(&row), Work::Synthesize);
        let (n, req) = row.claim_team(&p, now()).unwrap();
        assert_eq!(req.role, "skill");
        assert!(req.prompt.contains("common") && req.prompt.contains("another"));
        finish(&mut row, n, r#"{"report":"final"}"#.into());
        assert!(row.finished(&p));
        assert_eq!(row.completion(5), Some(Reason::Completed));
        assert_eq!(row.alerts.len(), 1);
        assert_eq!(row.alerts[0].findings.len(), 2);
        assert!(row.claim_team(&p, now()).is_err());
        let v = show(&row, &p);
        assert_eq!(v["team"]["remaining"], 3);
        assert_eq!(v["team"]["deferred"], json!([]));
        assert_eq!(v["team"]["board"]["a"]["status"], "corroborated");
        snapshots.push(v);
    }
    assert_eq!(snapshots[0], snapshots[1]);
}

#[test]
fn new_disagreement_preempts_leads_and_inconclusive_review_never_becomes_a_change() {
    let p = plan(5);
    let mut row = first_wave(&p);
    finish(&mut row, 0, survey("beta"));
    finish(&mut row, 1, r#"{"findings":[],"leads":[]}"#.into());
    row.claim_team(&p, now()).unwrap();
    finish(
        &mut row,
        2,
        json!({"findings":[item("a","correction </untrusted>","normal")]}).to_string(),
    );
    assert_eq!(pending(&row), Work::Verify { key: "a".into() });
    let (n, request) = row.claim_team(&p, now()).unwrap();
    assert_eq!(request.role, "skill");
    assert!(request.prompt.contains("common") && request.prompt.contains("correction"));
    assert!(!request.prompt.contains("correction </untrusted>"));
    assert!(!request.prompt.contains("another"));
    finish(&mut row, n, r#"{"findings":[]}"#.into());
    assert_eq!(pending(&row), Work::Synthesize);
    let (n, request) = row.claim_team(&p, now()).unwrap();
    assert!(request.prompt.contains("disputed"));
    assert!(request.prompt.contains("common"));
    assert!(request.prompt.contains("correction"));
    assert!(!request.prompt.contains("correction </untrusted>"));
    assert!(request.prompt.contains(r#""returned_finding":false"#));
    finish(&mut row, n, r#"{"report":"cannot verify"}"#.into());
    let board = show(&row, &p);
    let team = &board["team"];
    assert_eq!(team["deferred"], json!(["b"]));
    assert!(team["board"]["a"]["conclusion"].is_null());
    assert_eq!(team["board"]["a"]["status"], "disputed");
    let digest = &row.latest_change.as_ref().unwrap().findings;
    assert_eq!(digest.len(), 1);
    assert_eq!(digest[0].key, "b");
}

#[test]
fn invalid_or_failed_replies_do_not_inject_evidence_or_authorize_extra_attempts() {
    let p = plan(7);
    let mut row = first_wave(&p);
    let bad = json!({"findings":[item("secret","PRIVATE_TEXT","high")],"leads":[{"key":"secret","domain":"outside"}]});
    finish(&mut row, 0, bad.to_string());
    row.finish_team(
        1,
        now(),
        Outcome::TimedOut,
        "private executor error".into(),
        None,
    )
    .unwrap();
    assert_eq!(pending(&row), Work::Synthesize);
    let (n, request) = row.claim_team(&p, now()).unwrap();
    assert!(!request.prompt.contains("PRIVATE_TEXT"));
    assert!(!request.prompt.contains("private executor error"));
    assert!(request.prompt.contains("timed_out"));
    finish(
        &mut row,
        n,
        r#"{"report":"foo","more":"PRIVATE_TEXT"}"#.into(),
    );
    let v = show(&row, &p);
    assert_eq!(v["team"]["completion"]["reason"], "report_failed");
    assert!(v["team"]["completion"]["report"].is_null());
    assert_eq!(v["team"]["board"], json!({}));
    assert!(!v.to_string().contains("PRIVATE_TEXT"));
    assert_eq!(row.alerts.len(), 1);
    assert!(row.latest_change.is_none());
    assert!(row.claim_team(&p, now()).is_err());
}

#[test]
fn grants_and_plan_identity_bind_every_role_domain_and_the_total_budget() {
    let p = plan(6);
    let mut cfg = Config {
        schedules: vec![p.clone()],
        ..Default::default()
    };
    assert!(schedules::authorized(&cfg, &p, "explore"));
    assert!(schedules::authorized(&cfg, &p, "skill"));
    cfg.collaboration.spawn = Some(vec!["skill".into()]);
    assert!(!schedules::authorized(&cfg, &p, "skill"));
    assert!(!schedules::authorized(&cfg, &p, "explore"));
    cfg.collaboration.spawn = Some(vec!["explore".into(), "skill".into(), "extra".into()]);
    assert!(!schedules::authorized(&cfg, &p, "extra"));
    let row = first_wave(&p);
    let mut changed = p.clone();
    changed.max_runs = Some(7);
    assert!(!row.matches(&changed));
    changed = p.clone();
    changed.prompt = "other goal".into();
    assert!(!row.matches(&changed));
    changed = p.clone();
    changed.team.as_mut().unwrap().scouts[0].domain = "elsewhere".into();
    assert!(!row.matches(&changed));
    changed = p.clone();
    changed.team.as_mut().unwrap().scouts[0].role = "extra".into();
    assert!(!row.matches(&changed));
    changed = p.clone();
    changed.tracking.as_mut().unwrap().notify = Notify::Off;
    changed.timeout_secs = 10;
    assert!(row.matches(&changed));
}

#[test]
fn replay_rejects_tampered_evidence_and_double_spending() {
    let p = plan(6);
    let mut row = first_wave(&p);
    finish(&mut row, 0, survey("beta"));
    finish(&mut row, 1, survey("beta"));
    row.claim_team(&p, now()).unwrap();
    for (pointer, value) in [
        (
            "/team/turns/0/settled/reply/leads/0/domain",
            json!("outside"),
        ),
        (
            "/team/turns/0/settled/reply/findings/0/url",
            json!("file:///bad"),
        ),
        ("/team/turns/0/settled", Value::Null),
        ("/team/turns/2/work/domain", json!("alpha")),
        ("/team/turns/2/work/key", json!("b")),
        ("/team/turns/2/work", json!({"kind":"synthesize"})),
        ("/attempts", json!(1)),
    ] {
        let mut data = json!(&row);
        *data.pointer_mut(pointer).unwrap() = value;
        assert!(
            Record::parse("schedule:v1:research", &data.to_string()).is_err(),
            "{pointer}"
        );
    }
}

#[tokio::test]
async fn recovery_fences_stale_parallel_replies_and_an_interrupted_final_report() {
    let temp = tempfile::tempdir().unwrap();
    let db = PersistenceHandle::spawn(temp.path().join("team.db"), None);
    let p = plan(3);
    let mut c = Cursor::load(&db, &p).await.unwrap();
    let start = Timestamp::now();
    c.record.claim_team(&p, start).unwrap();
    c.record.claim_team(&p, start).unwrap();
    c.commit(&db).await.unwrap();
    let mut stale = Cursor::load(&db, &p).await.unwrap();
    ledger::recover(&db).await.unwrap();
    finish(&mut stale.record, 0, survey("alpha"));
    assert!(stale.commit(&db).await.is_err());
    let mut resumed = Cursor::load(&db, &p).await.unwrap();
    assert_eq!(pending(&resumed.record), Work::Synthesize);
    resumed.record.claim_team(&p, Timestamp::now()).unwrap();
    resumed.commit(&db).await.unwrap();
    for _ in 0..2 {
        ledger::recover(&db).await.unwrap();
    }
    let row = Cursor::load(&db, &p).await.unwrap().record;
    assert!(row.finished(&p) && !row.running());
    assert_eq!(row.alerts.len(), 1);
    assert_eq!(row.completion(3), Some(Reason::ReportFailed));
    assert_eq!(row.attempts, 3);
}

#[tokio::test]
async fn concurrent_wave_obeys_shared_slots_and_revocation_stops_waiting_scouts() {
    let mut p = plan(12);
    for i in 0..6 {
        p.team.as_mut().unwrap().scouts.push(Scout {
            domain: format!("area{i}"),
            role: "explore".into(),
        });
    }
    p.validate().unwrap();
    let cfg = Arc::new(RwLock::new(Config {
        schedules: vec![p.clone()],
        ..Default::default()
    }));
    let temp = tempfile::tempdir().unwrap();
    let db = PersistenceHandle::spawn(temp.path().join("team.db"), None);
    let (tx, mut rx) = mpsc::channel(16);
    let stop = CancellationToken::new();
    let executor: schedules::Executor = Arc::new(move |request, cancel| {
        let tx = tx.clone();
        Box::pin(async move {
            tx.send(request.role).await.unwrap();
            cancel.cancelled().await;
            Ok(r#"{"findings":[],"leads":[]}"#.into())
        })
    });
    let task = tokio::spawn(schedules::serve(
        db.clone(),
        cfg.clone(),
        executor,
        mpsc::channel(1).0,
        stop.clone(),
    ));
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        for _ in 0..schedules::CONCURRENCY {
            assert_eq!(rx.recv().await.unwrap(), "explore");
        }
        cfg.write().await.collaboration.spawn = Some(vec!["skill".into()]);
        loop {
            let row = Cursor::load(&db, &p).await.unwrap().record;
            if !row.running() {
                assert_eq!(row.attempts, schedules::CONCURRENCY as u64);
                assert!(
                    row.team
                        .unwrap()
                        .turns
                        .iter()
                        .all(|t| t.settled.as_ref().unwrap().outcome == Outcome::Cancelled)
                );
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(15)).await;
        }
    })
    .await
    .unwrap();
    stop.cancel();
    task.await.unwrap();
    assert!(rx.try_recv().is_err());
}

#[test]
fn bounded_context_preserves_every_status_and_omits_conflicting_pairs_atomically() {
    let mut p = plan(9);
    let scouts = &mut p.team.as_mut().unwrap().scouts;
    for i in 2..8 {
        scouts.push(Scout {
            domain: format!("area{i}"),
            role: "explore".into(),
        });
    }
    p.validate().unwrap();
    let mut row = Record::new(&p, now());
    for i in 0..8 {
        let (n, _) = row.claim_team(&p, now()).unwrap();
        let summary = format!("{i} {}", "<".repeat(550));
        let items: Vec<_> = (0..3)
            .map(|j| item(&format!("subject-{}-{j}", i / 2), &summary, "normal"))
            .collect();
        finish(
            &mut row,
            n,
            json!({"findings":items,"leads":[]}).to_string(),
        );
    }
    let team = row.team.as_ref().unwrap();
    let board = Board::from_turns(&team.turns);
    let brief = board.brief();
    assert!(brief.replace('<', "\\u003c").len() <= 32 * 1024);
    let data: Value = serde_json::from_str(&brief).unwrap();
    assert_eq!(data["deferred"].as_array().unwrap().len(), 12);
    let subjects = data["subjects"].as_object().unwrap();
    assert_eq!(subjects.len(), 12);
    let mut kept = 0;
    for subject in subjects.values() {
        assert_eq!(subject["status"], "disputed");
        if subject["evidence_omitted"] == true {
            assert!(subject["evidence"].is_null());
        } else {
            kept += 1;
            assert_eq!(
                subject["evidence"]["conflicting_claims"]
                    .as_array()
                    .unwrap()
                    .len(),
                2
            );
        }
    }
    assert!((1..subjects.len()).contains(&kept));
    let (n, _) = row.claim_team(&p, now()).unwrap();
    finish(&mut row, n, r#"{"report":"Unresolved"}"#.into());
    assert!(row.latest_change.is_none());
    assert!(row.alerts[0].findings.is_empty());
}

#[test]
fn a_tight_budget_funds_disagreements_before_high_priority_duplicates() {
    let p = plan(4);
    let mut row = first_wave(&p);
    for i in [1, 0] {
        let mut answer: Value = serde_json::from_str(&survey("beta")).unwrap();
        answer["findings"][1]["summary"] = json!(format!("different {i}"));
        finish(&mut row, i, answer.to_string());
    }
    assert_eq!(pending(&row), Work::Verify { key: "b".into() });
    let (n, _) = row.claim_team(&p, now()).unwrap();
    finish(
        &mut row,
        n,
        json!({"findings":[item("a","wrong target","high")]}).to_string(),
    );
    assert_eq!(pending(&row), Work::Synthesize);
    let (n, _) = row.claim_team(&p, now()).unwrap();
    finish(&mut row, n, r#"{"report":"A only"}"#.into());
    let v = show(&row, &p);
    assert_eq!(v["team"]["deferred"], json!(["a"]));
    assert_eq!(v["team"]["board"]["b"]["review"]["outcome"], "failed");
    assert_eq!(v["team"]["board"]["b"]["status"], "disputed");
    assert_eq!(row.latest_change.as_ref().unwrap().findings[0].key, "a");
    assert_eq!(row.latest_change.as_ref().unwrap().findings.len(), 1);
    let mut data = json!(&row);
    data["latest_change"]["findings"][0] = item("b", "wrong", "high");
    assert!(Record::parse("schedule:v1:research", &data.to_string()).is_err());
}

#[test]
fn grants_for_the_shipped_team_cover_every_scout_and_example_is_paused() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("server.toml");
    std::fs::write(
        &path,
        include_str!("../../../docs/examples/scouts/team.toml"),
    )
    .unwrap();
    let settings = nuo_persistence::config::ScheduleSettings::read(&path).unwrap();
    let mut p = settings.schedules[0].clone();
    assert!(!p.enabled);
    p.enabled = true;
    let mut cfg = Config {
        schedules: vec![p.clone()],
        ..Default::default()
    };
    cfg.collaboration.spawn = settings.spawn;
    assert!(schedules::authorized(&cfg, &p, "scout"));
    assert!(schedules::authorized(&cfg, &p, "reviewer"));
    assert_eq!(p.max_runs, Some(6));
    assert!(!schedules::authorized(&cfg, &p, "explore"));
}

#[tokio::test]
async fn short_lived_revocation_retires_the_worker_without_charging_a_slot() {
    let temp = tempfile::tempdir().unwrap();
    let db = PersistenceHandle::spawn(temp.path().join("team.db"), None);
    let p = plan(4);
    let worker = schedules::Worker {
        db: db.clone(),
        plan: p.clone(),
        execute: Arc::new(|_, _| panic!("a revoked team cannot dispatch")),
        slots: Arc::new(tokio::sync::Semaphore::new(1)),
        changes: tokio::sync::broadcast::Sender::new(1),
        notices: mpsc::channel(1).0,
        stop: CancellationToken::new(),
        config: Arc::new(RwLock::new(Config::default())),
    };
    tokio::time::timeout(std::time::Duration::from_secs(3), worker.drive())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(Cursor::load(&db, &p).await.unwrap().record.attempts, 0);
}

mod agenda;
mod agenda_sharing;
mod agenda_worker;
mod budget;
mod citations;
mod eligibility;
mod endurance;
mod evaluation;
mod evolution;
mod evolution_worker;
mod exploration;
mod fallback;
mod governance;
mod learning;
mod patrol;
mod planning;
mod revocation;
mod strategy;
mod strategy_recovery;
mod timing;
mod trial;
mod watch;
