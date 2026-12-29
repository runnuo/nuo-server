use super::*;
use nuo_persistence::config::Patrol;

const EMPTY: &str = r#"{"findings":[],"leads":[]}"#;
const REPORT: &str = r#"{"report":"Summary"}"#;

fn patrol(cycle: Option<u64>, total: Option<u64>) -> Schedule {
    let mut p = plan(12);
    p.every_secs = Some(60);
    p.team.as_mut().unwrap().patrol = Some(Patrol {
        runs_per_cycle: 4,
        recheck_after_secs: 600,
        cycle_budget_nano_usd: cycle,
        total_budget_nano_usd: total,
        planning: None,
    });
    p.validate().unwrap();
    p
}

fn charged(cost_nano_usd: u64) -> Usage {
    Usage {
        requests: 1,
        tokens: 11,
        cost_nano_usd,
        incomplete: false,
    }
}

// Replay at both commit boundaries. The next child must see the same
// allowance even if the daemon restarts between successive settlements.
fn claim(row: &mut Record, p: &Schedule) -> (usize, Dispatch) {
    let (index, request) = row.claim_team(p, row.next_due.unwrap()).unwrap();
    assert!(request.meter.is_some());
    *row = restored(row);
    (index, request)
}

fn settle(row: &mut Record, index: usize, answer: &str, usage: Usage) {
    let started = row.team.as_ref().unwrap().turns[index].started;
    row.finish_team(
        index,
        started,
        Outcome::Succeeded,
        answer.into(),
        Some(usage),
    )
    .unwrap();
    *row = restored(row);
    let done = row.team.as_ref().unwrap().turns[index]
        .settled
        .as_ref()
        .unwrap();
    assert_eq!(done.outcome, Outcome::Succeeded);
    assert_eq!(done.usage, Some(usage));
}

fn remaining(row: &Record) -> Option<u64> {
    row.team.as_ref().unwrap().remaining_spend()
}

#[test]
fn metered_surveys_serialize_and_only_the_cycle_allowance_resets() {
    let p = patrol(Some(10), Some(16));
    let mut row = Record::new(&p, now());
    let (first, _) = claim(&mut row, &p);
    assert_eq!(remaining(&row), Some(10));
    assert!(row.claim_team(&p, now()).is_err());
    assert_eq!(row.attempts, 1);
    settle(&mut row, first, EMPTY, charged(4));
    assert_eq!(remaining(&row), Some(6));
    let (second, _) = claim(&mut row, &p);
    settle(&mut row, second, EMPTY, charged(6));
    assert_eq!(remaining(&row), Some(0));
    assert_eq!(row.completion(2), Some(Reason::CycleCostLimit));
    assert_eq!(row.due(&p).unwrap().as_second(), now().as_second() + 60);
    assert!(row.claim_team(&p, now()).is_err());

    let (first, _) = claim(&mut row, &p);
    assert_eq!(first, 0);
    assert_eq!(remaining(&row), Some(6));
    assert!(row.claim_team(&p, row.next_due.unwrap()).is_err());
    settle(&mut row, first, EMPTY, charged(5));
    assert_eq!(remaining(&row), Some(1));
    let (second, _) = claim(&mut row, &p);
    settle(&mut row, second, EMPTY, charged(1));
    assert_eq!(row.completion(2), Some(Reason::CycleCostLimit));
    assert_eq!(row.completion(4), Some(Reason::TotalCostLimit));
    assert!(row.finished(&p));
    assert!(row.claim_team(&p, Timestamp::MAX).is_err());
    let status = show(&row, &p);
    assert_eq!(status["team"]["usage"]["cost_nano_usd"], 16);
    assert_eq!(status["team"]["cycle_usage"]["cost_nano_usd"], 6);
    assert_eq!(status["team"]["usage"]["requests"], 4);
    assert_eq!(status["team"]["usage"]["tokens"], 44);
}

#[test]
fn simultaneous_limits_keep_the_final_report_and_cannot_be_reset_by_a_policy_edit() {
    let p = patrol(Some(10), Some(10));
    let mut row = Record::new(&p, now());
    for (cost, reply) in [(2, EMPTY), (3, EMPTY), (5, REPORT)] {
        let (index, _) = claim(&mut row, &p);
        settle(&mut row, index, reply, charged(cost));
    }
    assert_eq!(row.completion(3), Some(Reason::TotalCostLimit));
    assert!(row.finished(&p));
    let status = show(&row, &p);
    assert_eq!(status["team"]["completion"]["report"], "Summary");
    assert_eq!(status["team"]["remaining"], 9);
    for edited in [
        patrol(Some(9), Some(10)),
        patrol(Some(10), Some(20)),
        patrol(None, None),
    ] {
        assert!(!row.matches(&edited));
        assert!(row.claim_team(&edited, Timestamp::MAX).is_err());
    }
}

#[test]
fn a_single_expensive_survey_never_publishes_partial_evidence_or_starves_the_other_domain() {
    let p = patrol(Some(10), None);
    let mut row = Record::new(&p, now());
    let (first, _) = claim(&mut row, &p);
    let partial = json!({"findings":[item("partial","NOT_YET_SHARED","high")],"leads":[]});
    // A completed provider call can exceed the threshold. Keep its full cost.
    settle(&mut row, first, &partial.to_string(), charged(11));
    assert_eq!(row.completion(1), Some(Reason::CycleCostLimit));
    assert_eq!(remaining(&row), Some(0));
    assert!(row.latest_change.is_none());
    assert_eq!(row.alerts.len(), 1);
    assert!(row.alerts[0].findings.is_empty());
    let status = show(&row, &p);
    assert_eq!(status["team"]["usage"]["cost_nano_usd"], 11);
    assert_eq!(status["team"]["knowledge"], json!({}));
    assert_eq!(status["team"]["cycles"][0]["changed"], json!([]));

    for domain in ["beta", "alpha"] {
        let (index, req) = claim(&mut row, &p);
        let team = row.team.as_ref().unwrap();
        assert_eq!(team.turns[index].work.domain(), Some(domain));
        assert_eq!(remaining(&row), Some(10 - index as u64));
        assert!(!req.prompt.contains("NOT_YET_SHARED"));
        settle(&mut row, index, EMPTY, charged(1));
    }
    assert_eq!(pending(&row), Work::Synthesize);
    let (index, req) = claim(&mut row, &p);
    assert!(!req.prompt.contains("NOT_YET_SHARED"));
    settle(&mut row, index, REPORT, charged(1));
    assert_eq!(row.completion(4), Some(Reason::Completed));
    assert!(row.latest_change.is_none());
}

#[test]
fn incomplete_charges_preserve_known_spend_and_stop_any_monetary_policy() {
    for p in [patrol(Some(10), None), patrol(None, Some(10))] {
        let mut row = Record::new(&p, now());
        let (index, _) = claim(&mut row, &p);
        settle(
            &mut row,
            index,
            EMPTY,
            Usage {
                incomplete: true,
                ..charged(3)
            },
        );
        assert_eq!(row.completion(1), Some(Reason::CostUnknown));
        assert!(row.finished(&p));
        assert!(row.claim_team(&p, Timestamp::MAX).is_err());
        let status = show(&row, &p);
        assert_eq!(status["team"]["usage"]["cost_nano_usd"], 3);
        assert_eq!(status["team"]["usage"]["incomplete"], true);
        let mut broken = json!(&row);
        broken["team"]["turns"][0]["settled"]["usage"] = Value::Null;
        assert!(Record::parse("schedule:v1:research", &broken.to_string()).is_err());
    }
}

#[tokio::test]
async fn recovery_stops_on_unknown_spend_only_when_a_monetary_limit_applies() {
    for limit in [Some(10), None] {
        let dir = tempfile::tempdir().unwrap();
        let db = PersistenceHandle::spawn(dir.path().join("patrol.db"), None);
        let p = patrol(None, limit);
        let mut cursor = Cursor::load(&db, &p).await.unwrap();
        claim(&mut cursor.record, &p);
        cursor.commit(&db).await.unwrap();
        ledger::recover(&db).await.unwrap();
        ledger::recover(&db).await.unwrap();
        let mut row = Cursor::load(&db, &p).await.unwrap().record;
        assert_eq!(row.attempts, 1);
        let status = show(&row, &p);
        assert_eq!(status["history"][0]["outcome"], "interrupted");
        assert_eq!(status["team"]["usage"]["incomplete"], true);
        if limit.is_some() {
            assert_eq!(row.completion(1), Some(Reason::CostUnknown));
            assert!(row.finished(&p));
            assert!(row.claim_team(&p, Timestamp::MAX).is_err());
        } else {
            assert_eq!(row.completion(1), None);
            let (second, _) = claim(&mut row, &p);
            assert_eq!(second, 1);
            settle(&mut row, second, EMPTY, charged(1));
            let (report, _) = claim(&mut row, &p);
            settle(&mut row, report, REPORT, charged(1));
            assert_eq!(row.completion(3), Some(Reason::Completed));
            assert!(row.due(&p).is_some());
            let (next, _) = claim(&mut row, &p);
            assert_eq!(next, 0);
            assert_eq!(row.attempts, 4);
            assert_eq!(show(&row, &p)["team"]["usage"]["incomplete"], true);
        }
    }
}
