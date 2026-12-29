use super::{
    patrol::{at, observe, report, routine, run},
    *,
};
use crate::schedules::team::exploration::digest;
use crate::schedules::team::watch::Scan;
use std::collections::BTreeMap;

fn plan_with_watch(ttl: u32) -> Schedule {
    let mut p = routine(12, ttl);
    p.team.as_mut().unwrap().watch = Some(
        serde_json::from_value(json!({
            "max_deferrals":2,
            "sources":[
                {"domain":"alpha","url":"https://example.org/a"},
                {"domain":"beta","url":"https://example.org/b"}
            ]
        }))
        .unwrap(),
    );
    p.validate().unwrap();
    p
}

fn readings(a: &str) -> BTreeMap<String, String> {
    [("alpha".into(), digest(a)), ("beta".into(), digest("b"))].into()
}

fn survey_pages(row: &mut Record, p: &Schedule, t: i64, a: &str) {
    let mut results = readings(a);
    for (index, domain, key) in [(0, "alpha", "a"), (1, "beta", "b")] {
        let task = run(row, p, t, observe(vec![item(key, "present", "normal")]));
        assert!(task.contains(&format!("owner's fixed source https://example.org/{key}")));
        row.team
            .as_mut()
            .unwrap()
            .record_page(index, results.remove(domain).unwrap());
        *row = restored(row);
    }
}

fn baseline(p: &Schedule, t: i64) -> Record {
    let mut row = Record::new(p, at(t));
    assert!(!row.start_scan(at(t)).unwrap());
    survey_pages(&mut row, p, t, "a");
    report(&mut row, p, t);
    row
}

#[test]
fn a_pending_check_cannot_issue_a_claim_or_introduce_unaccounted_reads() {
    let p = plan_with_watch(1800);
    let blocked = |row: &Record| {
        let mut restored = restored(row);
        assert!(
            restored
                .allocate_team(&p, at(120), &Default::default(), &[])
                .is_err()
        );

        let key = format!("{}{}", ledger::PREFIX, p.id);
        let mut raw = json!(row);
        let checks = &mut raw["team"]["watch"]["checks"];
        *checks = json!(checks.as_u64().unwrap() + 1);
        assert!(Record::parse(&key, &raw.to_string()).is_err());
    };
    blocked(&Record::new(&p, at(0)));
    let mut row = baseline(&p, 0);
    assert!(row.start_scan(at(60)).unwrap());
    blocked(&row);
    assert!(
        row.finish_scan(Scan(Some(readings("a"))), &Default::default(), at(61))
            .unwrap()
    );
    blocked(&row);
}

#[test]
fn only_matching_complete_reads_defer_and_never_refresh_claims_or_consume_slots() {
    let p = plan_with_watch(1800);
    let mut row = baseline(&p, 0);
    let before = show(&row, &p);
    for t in [60, 120] {
        assert!(row.start_scan(at(t)).unwrap());
        row = restored(&row);
        assert!(
            row.finish_scan(Scan(Some(readings("a"))), &Default::default(), at(t + 2))
                .unwrap()
        );
        row = restored(&row);
        assert_eq!(row.due(&p), Some(at(t + 60)));
        assert!(row.start_scan(at(t + 5)).is_err());
        let after = show(&row, &p);
        for field in ["cycles", "knowledge", "usage", "sources", "remaining"] {
            assert_eq!(after["team"][field], before["team"][field], "{field}");
        }
        assert_eq!(after["next_due"], json!(at(t + 60)));
        assert_eq!(after["team"]["watch"]["total_deferrals"], t / 60);
        assert_eq!(after["latest_change"], before["latest_change"]);
        assert_eq!(row.alerts.len(), 1);
        assert_eq!(row.attempts, 3);
        assert!(!after.to_string().contains(&digest("a")));
    }
    assert!(!row.start_scan(at(180)).unwrap());
    survey_pages(&mut row, &p, 180, "second");
    report(&mut row, &p, 180);
    let watch = &show(&row, &p)["team"]["watch"];
    assert_eq!(watch["status"], "refresh");
    assert_eq!(watch["consecutive_deferrals"], 0);
    assert_eq!(watch["checks"], 2);
    assert_eq!(row.due(&p), Some(at(240)));
    assert_eq!(row.attempts, 6);
}

#[test]
fn changed_unavailable_and_lost_checks_force_new_surveys_without_replaying_io() {
    let p = plan_with_watch(3600);
    let mut row = baseline(&p, 0);
    for (t, status, pages) in [
        (60, "changed", Some(readings("new"))),
        (120, "unavailable", None),
        (180, "interrupted", None),
    ] {
        assert!(row.start_scan(at(t)).unwrap());
        row = restored(&row);
        if status == "interrupted" {
            assert!(!row.start_scan(at(t)).unwrap());
        } else {
            assert!(
                !row.finish_scan(Scan(pages), &Default::default(), at(t))
                    .unwrap()
            );
        }
        survey_pages(&mut row, &p, t, "new");
        report(&mut row, &p, t);
        let watch = &show(&row, &p)["team"]["watch"];
        assert_eq!(watch["status"], status);
        assert_eq!(watch["checks"], t / 60);
        assert_eq!(watch["total_deferrals"], 0);
    }
    assert!(row.finished(&p));
    assert!(row.start_scan(at(240)).is_err());
}

#[test]
fn missing_receipts_failed_reports_and_expiring_evidence_never_defer() {
    let p = plan_with_watch(120);
    let mut row = baseline(&p, 0);
    assert!(!row.start_scan(at(60)).unwrap());
    let p = plan_with_watch(3600);
    let mut row = Record::new(&p, at(0));
    assert!(!row.start_scan(at(0)).unwrap());
    // A model can cite both pages without actually opening either.
    for key in ["a", "b"] {
        run(
            &mut row,
            &p,
            0,
            observe(vec![item(key, "present", "normal")]),
        );
    }
    report(&mut row, &p, 0);
    assert!(!row.start_scan(at(60)).unwrap());
    survey_pages(&mut row, &p, 60, "a");
    run(&mut row, &p, 60, json!({"report":""}));
    assert_eq!(
        show(&row, &p)["team"]["completion"]["reason"],
        "report_failed"
    );
    assert!(!row.start_scan(at(120)).unwrap());
    survey_pages(&mut row, &p, 120, "a");
    report(&mut row, &p, 120);
    assert_eq!(show(&row, &p)["team"]["watch"]["checks"], 0);
}

#[test]
fn persisted_deferrals_require_a_real_settlement_and_the_matching_clock() {
    let p = plan_with_watch(3600);
    let mut row = baseline(&p, 0);
    assert!(row.start_scan(at(190)).unwrap());
    assert!(
        row.finish_scan(Scan(Some(readings("a"))), &Default::default(), at(191))
            .unwrap()
    );
    assert_eq!(restored(&row).due(&p), Some(at(240)));
    let key = format!("{}{}", ledger::PREFIX, p.id);
    for (field, value) in [
        ("pages", json!({})),
        ("until", json!(at(250))),
        ("checks", json!(0)),
        ("consecutive", json!(3)),
        ("deferred", json!(20)),
    ] {
        let mut raw = json!(&row);
        raw["team"]["watch"][field] = value;
        assert!(Record::parse(&key, &raw.to_string()).is_err(), "{field}");
    }
}

#[test]
fn example_loads_paused_and_the_source_set_is_part_of_plan_identity() {
    let table: toml::Table = toml::from_str(include_str!(
        "../../../../docs/examples/scouts/watch-trial.toml"
    ))
    .unwrap();
    let mut p: Schedule = table["schedules"][0].clone().try_into().unwrap();
    assert!(!p.enabled);
    p.validate().unwrap();
    let row = Record::new(&p, now());
    assert!(restored(&row).matches(&p));
    p.team.as_mut().unwrap().watch.as_mut().unwrap().sources[0]
        .url
        .push_str("/other");
    assert!(!row.matches(&p));
}

#[test]
fn a_new_owner_challenge_or_evidence_expiring_during_the_read_blocks_deferral() {
    use crate::schedules::signals::Rating;
    use nuo_persistence::config::Planning;
    let mut p = plan_with_watch(3600);
    p.team.as_mut().unwrap().patrol.as_mut().unwrap().planning = Some(Planning {
        min_interval_secs: 60,
        max_interval_secs: 60,
        learning: true,
    });
    let mut row = baseline(&p, 0);
    assert!(row.start_scan(at(60)).unwrap());
    let mut owner = Decisions::default();
    let list = row.learning_feedback(&mut owner.ratings, None).unwrap();
    let reference = list["findings"][0]["reference"].as_str().unwrap();
    row.learning_feedback(&mut owner.ratings, Some((reference, Rating::Disputed)))
        .unwrap();
    assert!(
        !row.finish_scan(Scan(Some(readings("a"))), &owner, at(61))
            .unwrap()
    );
    let (i, _) = row.allocate_team(&p, at(61), &owner, &[]).unwrap();
    assert_eq!(i, 0);
    let view = show(&restored(&row), &p);
    assert_eq!(view["team"]["watch"]["status"], "work_due");
    assert_eq!(
        view["team"]["learning"]["ratings"][list["findings"][0]["key"].as_str().unwrap()],
        "disputed"
    );

    let p = plan_with_watch(155);
    let mut row = baseline(&p, 0);
    assert!(row.start_scan(at(60)).unwrap());
    assert!(
        !row.finish_scan(Scan(Some(readings("a"))), &Default::default(), at(121))
            .unwrap()
    );
}

#[tokio::test]
async fn web_checks_share_admission_and_survive_sqlite_reopen_without_a_model_call() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let temp = tempfile::tempdir().unwrap();
    let db = PersistenceHandle::spawn(temp.path().join("watch.db"), None);
    let t = Timestamp::now().as_second() - now().as_second() - 90;
    let mut p = plan_with_watch(1800);
    p.at = Some(at(t));
    let mut cursor = Cursor::load(&db, &p).await.unwrap();
    cursor.record = baseline(&p, t);
    cursor.commit(&db).await.unwrap();
    let reads = Arc::new(AtomicUsize::new(0));
    let count = reads.clone();
    let worker = schedules::Worker {
        db: db.clone(),
        plan: p.clone(),
        execute: Arc::new(move |request, _| {
            let reads = count.clone();
            Box::pin(async move {
                assert!(request.meter.is_none());
                assert_eq!(request.role, "explore");
                let url = request.watch_url.unwrap();
                reads.fetch_add(1, Ordering::SeqCst);
                Ok(digest(url.rsplit('/').next().unwrap()).into())
            })
        }),
        slots: Arc::new(tokio::sync::Semaphore::new(1)),
        changes: tokio::sync::broadcast::Sender::new(1),
        notices: mpsc::channel(1).0,
        stop: CancellationToken::new(),
        config: Arc::new(RwLock::new(Config {
            schedules: vec![p.clone()],
            ..Default::default()
        })),
    };
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        worker.run_team(&mut cursor),
    )
    .await
    .unwrap()
    .unwrap();
    let after = Cursor::load(&db, &p).await.unwrap();
    assert_eq!(reads.load(Ordering::SeqCst), 2);
    assert_eq!(after.record.attempts, 3);
    assert_eq!(after.record.due(&p), Some(at(t + 120)));
    assert_eq!(worker.slots.available_permits(), 1);
    assert_eq!(
        show(&after.record, &p)["team"]["watch"]["status"],
        "deferred"
    );
}
