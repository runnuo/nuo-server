use super::*;
use crate::schedules::{
    tests::{at, config, db, plan},
    *,
};
use serde_json::json;

#[tokio::test]
async fn wave_reserves_before_concurrent_execution_and_returns_in_submission_order() {
    let (_dir, db) = db();
    let mut p = plan("wave");
    p.max_runs = Some(1);
    p.app = Some(
        serde_json::from_value(
            json!({"id":"review","sha256":"b".repeat(64),"state_version":1,"max_tasks":2}),
        )
        .unwrap(),
    );
    let mut cursor = Cursor::load(&db, &p).await.unwrap();
    cursor.record.claim(&p, at(100)).unwrap();
    let barrier = Arc::new(tokio::sync::Barrier::new(2));
    let reader = db.clone();
    let worker = Worker {
        plan: p.clone(),
        db,
        config: config(vec![p.clone()]),
        slots: Arc::new(Semaphore::new(2)),
        stop: CancellationToken::new(),
        changes: broadcast::channel(1).0,
        notices: mpsc::channel(1).0,
        execute: Arc::new(move |request, _| {
            let barrier = barrier.clone();
            let reader = reader.clone();
            Box::pin(async move {
                let stored = Cursor::load(&reader, &request.plan)
                    .await
                    .unwrap()
                    .record
                    .app
                    .unwrap();
                assert_eq!(stored.tasks, 2);
                assert!(stored.charges.iter().all(|c| c.incomplete));
                assert!(matches!(stored.pending, Some(Pending::Run)));
                barrier.wait().await;
                if request.prompt == "first" {
                    tokio::time::sleep(Duration::from_millis(10)).await
                }
                Ok(request.prompt.into())
            })
        }),
    };
    let mut event = Event {
        change: None,
        abi: nuo_app_sdk::ABI,
        cycle: 1,
        instance: p.id.clone(),
        started: 1,
        now: 1,
        interval_secs: None,
        objective: p.prompt.clone(),
        settings: Value::Null,
        state: Value::Null,
        pages: vec![],
        remaining: 2,
        results: vec![],
    };
    let requests = ["first", "second"]
        .map(|label| {
            let mut r = Dispatch::new(&p);
            r.prompt = label.into();
            r.meter = Some(ScheduledMeter::new(None));
            r
        })
        .into();
    let result = tokio::time::timeout(
        Duration::from_secs(3),
        worker.wave(
            &mut cursor,
            &mut event,
            requests,
            Pending::Run,
            Deadline(None),
            false,
        ),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(result.is_none());
    assert_eq!(event.remaining, 0);
    assert_eq!(event.results[0].answer.as_deref(), Some("first"));
    assert_eq!(event.results[1].answer.as_deref(), Some("second"));
    let stored = Cursor::load(&worker.db, &p)
        .await
        .unwrap()
        .record
        .app
        .unwrap();
    assert!(stored.pending.is_none());
    assert_eq!(stored.charges.len(), 2);
    assert_eq!(stored.charges[1].task, 2);
    assert!(
        stored.charges.iter().all(|c| !c.incomplete
            && c.outcome == Some(Outcome::Succeeded)
            && c.elapsed_ms.is_some())
    );
    // An expired cycle cannot consume a fresh task, even with free permits.
    event.remaining = 1;
    let end = worker
        .wave(
            &mut cursor,
            &mut event,
            vec![Dispatch::new(&p)],
            Pending::Run,
            Deadline(Some(Instant::now())),
            false,
        )
        .await
        .unwrap();
    assert!(matches!(end, Some(End::Stop(Outcome::TimedOut, _))));
    assert_eq!(event.remaining, 1);
    assert_eq!(checkpoint(&mut cursor).unwrap().tasks, 2);
}

#[test]
fn most_restrictive_budget_wins_and_unknown_spend_blocks_shared_limits() {
    let mut policy: AppPlan = serde_json::from_value(
        json!({"id":"review","sha256":"b".repeat(64),"state_version":1,"max_tasks":2,
        "max_cost_nano_usd":100,"cycle_budget_nano_usd":30,"task_budget_nano_usd":15}),
    )
    .unwrap();
    let mut app = Checkpoint::new(&policy);
    app.cost_nano_usd = 70;
    app.charges.push(Charge {
        read_status: None,
        missing_price: false,
        outcome: Some(Outcome::Succeeded),
        elapsed_ms: Some(1),
        cycle: 2,
        task: 3,
        role: "reviewer".into(),
        cost_nano_usd: 25,
        requests: 1,
        tokens: 1,
        incomplete: false,
    });
    assert_eq!(app.allowance(&policy, 2), Some(5));
    assert_eq!(app.allowance(&policy, 3), Some(15));
    app.cost_nano_usd = 97;
    assert_eq!(app.allowance(&policy, 2), Some(3));
    app.incomplete = true;
    app.charges[0].incomplete = true;
    app.charges[0].missing_price = true;
    app.charges[0].read_status = Some(nuo_agent::spawn::ReadStatus::Truncated);
    for task in 4..10 {
        let mut sample = app.charges[0].clone();
        sample.task = task;
        app.charges.push(sample);
    }
    let usage = app.usage();
    assert!(usage.incomplete);
    assert_eq!(usage.recent_tasks.len(), 4);
    assert_eq!(usage.recent_tasks[0].task, 9);
    assert!(usage.recent_tasks[0].missing_price);
    assert_eq!(
        usage.recent_tasks[0].read_status,
        Some(nuo_protocol::plugin::runtime::ReadResult::Truncated)
    );
    assert!(!serde_json::to_string(&usage).unwrap().contains("reviewer"));
    assert_eq!(app.allowance(&policy, 3), Some(0));
    policy.max_cost_nano_usd = None;
    assert_eq!(app.allowance(&policy, 2), Some(0));
    assert_eq!(app.allowance(&policy, 3), Some(0));
    policy.cycle_budget_nano_usd = None;
    assert_eq!(app.allowance(&policy, 3), Some(0));
}

fn report_event(cycle: u64, results: Vec<Receipt>) -> Event {
    Event {
        change: None,
        abi: nuo_app_sdk::ABI,
        instance: "audit".into(),
        cycle,
        started: 1_700_000_100,
        now: 1_700_000_105,
        interval_secs: Some(60),
        objective: "version".into(),
        settings: Value::Null,
        state: Value::Null,
        pages: vec!["https://one.example/a".into()],
        remaining: 1,
        results,
    }
}

fn confirmed_report() -> (Event, nuo_app_sdk::StructuredReport) {
    use nuo_app_sdk::{
        Conclusion, EvidenceRecord, EvidenceStatus, Observation, Receipt, ReceiptStatus,
        StructuredReport, WORKFLOW_REPORT_VERSION,
    };
    let url = "https://one.example/a";
    let digest = "a".repeat(64);
    let confirmed_receipt = Receipt {
        role: "scout".into(),
        answer: Some(json!({"key":"version","summary":"1.85.0","url":url}).to_string()),
        observation: Some(Observation {
            url: url.into(),
            digest: digest.clone(),
            quoted_fields: vec!["summary".into()],
        }),
        read_status: Some(nuo_app_sdk::ReadStatus::Confirmed),
        observed_at: Some(1_700_000_101),
        ..Default::default()
    };
    let event = report_event(2, vec![confirmed_receipt]);
    let sr = StructuredReport {
        version: WORKFLOW_REPORT_VERSION,
        cycle: 2,
        deferred: false,
        review_required: false,
        milestone: None,
        summary: Some("Confirmed".into()),
        conclusions: vec![Conclusion {
            key: "version".into(),
            value: Some("1.85.0".into()),
            status: EvidenceStatus::Verified,
            changed: true,
            evidence_cycle: 2,
            reason: None,
            evidence: vec![EvidenceRecord {
                source: "a".into(),
                publisher: Some("one".into()),
                url: url.into(),
                quote: Some("1.85.0".into()),
                quote_verified: true,
                receipt_status: ReceiptStatus::Confirmed,
                receipt_digest: Some(digest.clone()),
                observed_at: 1_700_000_101,
                reason: None,
                owner_only: false,
            }],
            owner_only: false,
        }],
        diagnostics: vec![],
    };
    (event, sr)
}

#[test]
fn structured_report_enforces_current_quote_and_historical_host_attestation() {
    use attestation::verify_structured_report;
    use nuo_app_sdk::StructuredReport;
    let (event, sr) = confirmed_report();
    let url = &event.pages[0];
    let digest = sr.conclusions[0].evidence[0]
        .receipt_digest
        .clone()
        .unwrap();
    let committed_cycle_2 = verify_structured_report(sr.clone(), true, &event, &[]).unwrap();

    // Failed cycle cannot claim Verified conclusions.
    assert!(verify_structured_report(sr.clone(), false, &event, &[]).is_err());

    // Wrong cycle is rejected.
    let mut wrong_cycle = sr.clone();
    wrong_cycle.cycle = 1;
    wrong_cycle.conclusions[0].evidence_cycle = 1;
    assert!(verify_structured_report(wrong_cycle, true, &event, &[]).is_err());

    // Forged digest not attested by the host in this cycle is rejected.
    let mut forged_digest = sr.clone();
    forged_digest.conclusions[0].evidence[0].receipt_digest = Some("f".repeat(64));
    assert!(verify_structured_report(forged_digest, true, &event, &[]).is_err());

    // Claiming quote_verified=true with text that does not match a host-verified
    // quoted field in Receipt.answer is rejected.
    let mut forged_quote = sr.clone();
    forged_quote.conclusions[0].evidence[0].quote = Some("fabricated quote".into());
    assert!(verify_structured_report(forged_quote, true, &event, &[]).is_err());

    // A model-free Pending::Read receipt (no answer, empty quoted_fields) attests
    // the read digest when quote_verified=false, but MUST NOT attest quote_verified=true.
    let read_only_event = report_event(
        2,
        vec![Receipt {
            role: "scout".into(),
            answer: None,
            observation: Some(Observation {
                url: url.into(),
                digest: digest.clone(),
                quoted_fields: vec![],
            }),
            read_status: Some(nuo_app_sdk::ReadStatus::Confirmed),
            observed_at: Some(1_700_000_101),
            ..Default::default()
        }],
    );
    assert!(verify_structured_report(sr.clone(), true, &read_only_event, &[]).is_err());
    let mut unverified_quote_sr = sr.clone();
    unverified_quote_sr.conclusions[0].evidence[0].quote_verified = false;
    assert!(verify_structured_report(unverified_quote_sr, true, &read_only_event, &[]).is_ok());

    // Cycle 3 deferred report citing cycle 2's host-committed evidence succeeds
    // when prior history contains cycle 2, and is rejected if spoofed without history.
    let event3 = report_event(
        3,
        vec![Receipt {
            role: "scout".into(),
            answer: None,
            observation: Some(Observation {
                url: url.into(),
                digest: digest.clone(),
                quoted_fields: vec![],
            }),
            read_status: Some(nuo_app_sdk::ReadStatus::Confirmed),
            observed_at: Some(1_700_000_200),
            ..Default::default()
        }],
    );
    let mut deferred_sr = sr.clone();
    deferred_sr.cycle = 3;
    deferred_sr.deferred = true;
    deferred_sr.conclusions[0].evidence_cycle = 2;
    deferred_sr.conclusions[0].changed = false;
    assert!(
        verify_structured_report(deferred_sr.clone(), true, &event3, &[]).is_err(),
        "historical evidence_cycle bypass must be rejected without prior committed report"
    );
    assert!(
        verify_structured_report(deferred_sr.clone(), true, &event3, &[&committed_cycle_2]).is_ok()
    );

    // Mutating the historical quote or digest on a deferred carry-forward is rejected.
    let mut tampered_quote = deferred_sr.clone();
    tampered_quote.conclusions[0].evidence[0].quote = Some("1.99.0".into());
    assert!(
        verify_structured_report(tampered_quote, true, &event3, &[&committed_cycle_2]).is_err()
    );

    let mut tampered_digest = deferred_sr;
    tampered_digest.conclusions[0].evidence[0].receipt_digest = Some("b".repeat(64));
    assert!(
        verify_structured_report(tampered_digest, true, &event3, &[&committed_cycle_2]).is_err()
    );

    // Non-receipt `Reported` conclusions succeed on a completed cycle without web
    // observations, but are still rejected on failed cycles (`success = false`).
    let reported_event = report_event(1, vec![]);
    let reported_sr = StructuredReport {
        version: nuo_app_sdk::WORKFLOW_REPORT_VERSION,
        cycle: 1,
        deferred: false,
        review_required: false,
        milestone: None,
        summary: Some("Correctness and coverage approved.".into()),
        conclusions: vec![nuo_app_sdk::Conclusion {
            key: "recommendation".into(),
            value: Some("approved".into()),
            status: nuo_app_sdk::EvidenceStatus::Reported,
            changed: true,
            evidence_cycle: 1,
            reason: None,
            evidence: vec![],
            owner_only: false,
        }],
        diagnostics: vec![],
    };
    assert!(verify_structured_report(reported_sr.clone(), true, &reported_event, &[]).is_ok());
    assert!(verify_structured_report(reported_sr, false, &reported_event, &[]).is_err());
}

#[test]
fn historical_verified_conclusions_require_an_unchanged_host_commit() {
    use attestation::verify_structured_report;
    use nuo_app_sdk::{EvidenceStatus, StructuredReport};
    let (event, mut sr) = confirmed_report();
    let committed = verify_structured_report(sr.clone(), true, &event, &[]).unwrap();
    let next = report_event(3, vec![]);
    sr.cycle = next.cycle;
    sr.deferred = true;
    sr.conclusions[0].changed = false;
    let carry = verify_structured_report(sr.clone(), true, &next, &[&committed]).unwrap();
    let reject = |edit: fn(&mut StructuredReport)| {
        let mut altered = sr.clone();
        edit(&mut altered);
        assert!(
            verify_structured_report(altered.clone(), true, &next, &[&committed]).is_err(),
            "accepted a rewritten historical assertion: {altered:?}"
        );
    };
    reject(|r| r.conclusions[0].changed = true);
    reject(|r| r.deferred = false);
    reject(|r| r.conclusions[0].value = Some("1.99.0".into()));
    reject(|r| r.conclusions[0].key = "another".into());
    reject(|r| r.conclusions[0].evidence[0].observed_at += 60);
    reject(|r| r.conclusions[0].evidence[0].publisher = Some("another".into()));
    reject(|r| r.conclusions[0].evidence[0].quote_verified = false);

    // The same receipt is insufficient if it backed a withheld conclusion.
    for status in [
        EvidenceStatus::Conflict,
        EvidenceStatus::Unverified,
        EvidenceStatus::Expired,
    ] {
        let (_, mut withheld) = confirmed_report();
        withheld.conclusions[0].status = status;
        let prior = verify_structured_report(withheld, false, &event, &[]).unwrap();
        assert!(verify_structured_report(sr.clone(), true, &next, &[&prior]).is_err());
    }
    let mut restricted = committed.clone();
    restricted.conclusions[0].owner_only = true;
    assert!(verify_structured_report(sr.clone(), true, &next, &[&restricted]).is_err());
    restricted.conclusions[0].owner_only = false;
    restricted.conclusions[0].evidence[0].owner_only = true;
    assert!(verify_structured_report(sr.clone(), true, &next, &[&restricted]).is_err());

    // An unchanged carry can itself attest the same original evidence in a later cycle.
    sr.cycle = 4;
    assert!(verify_structured_report(sr, true, &report_event(4, vec![]), &[&carry]).is_ok());
}

#[test]
fn partial_history_does_not_hide_an_archived_conclusion_or_allow_splicing() {
    use attestation::{missing_historical_cycles, verify_structured_report};
    let (mut event, mut sr) = confirmed_report();
    let mut other = sr.conclusions[0].clone();
    other.key = "tools".into();
    let mut receipt = event.results[0].clone();
    let observation = receipt.observation.as_mut().unwrap();
    observation.url = "https://two.example/b".into();
    observation.digest = "b".repeat(64);
    other.evidence[0].url = observation.url.clone();
    other.evidence[0].receipt_digest = Some(observation.digest.clone());
    event.results.push(receipt);
    sr.conclusions.push(other);
    let archived = verify_structured_report(sr.clone(), true, &event, &[]).unwrap();

    sr.cycle = 13;
    sr.deferred = true;
    for item in &mut sr.conclusions {
        item.changed = false;
    }
    let mut partial = sr.clone();
    partial.conclusions.pop();
    let mut hot = verify_structured_report(
        partial.clone(),
        true,
        &report_event(13, vec![]),
        &[&archived],
    )
    .unwrap();
    let next = report_event(14, vec![]);
    partial.cycle = next.cycle;
    sr.cycle = next.cycle;
    assert!(missing_historical_cycles(&partial, next.cycle, [&hot]).is_empty());
    assert_eq!(missing_historical_cycles(&sr, next.cycle, []), [2]);
    assert!(missing_historical_cycles(&sr, next.cycle, [&archived]).is_empty());
    assert_eq!(missing_historical_cycles(&sr, next.cycle, [&hot]), [2]);
    assert!(verify_structured_report(sr.clone(), true, &next, &[&hot, &archived]).is_ok());
    // A pre-existing report that presented old evidence as a new change
    // cannot itself become an authority or suppress lookup of the original.
    hot.conclusions[0].changed = true;
    assert_eq!(missing_historical_cycles(&partial, next.cycle, [&hot]), [2]);
    assert!(verify_structured_report(partial, true, &next, &[&hot]).is_err());
    let other = sr.conclusions.pop().unwrap();
    sr.conclusions[0].evidence.extend(other.evidence);
    assert!(verify_structured_report(sr, true, &next, &[&hot, &archived]).is_err());
}
