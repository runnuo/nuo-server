use super::*;
use serde_json::json;

fn example() -> Schedule {
    let mut p = plan("audit");
    p.max_runs = Some(1);
    p.app = Some(
        serde_json::from_value(
            json!({"id":"audit","sha256":"a".repeat(64),"state_version":1,"max_tasks":2}),
        )
        .unwrap(),
    );
    p
}
#[test]
fn app_pins_identity_and_requires_live_role_grants() {
    let mut p = example();
    p.validate().unwrap();
    let row = Record::new(&p, at(0));
    p.app.as_mut().unwrap().sha256 = "b".repeat(64);
    assert!(row.matches(&p));
    p.app.as_mut().unwrap().state_version = 2;
    assert!(!row.matches(&p));
    p.app.as_mut().unwrap().delegates = vec!["scout".into()];
    let mut cfg = Config {
        schedules: vec![p.clone()],
        ..Default::default()
    };
    assert!(!authorized(&cfg, &p, "scout"));
    cfg.collaboration.spawn = Some(vec!["explore".into(), "scout".into()]);
    assert!(authorized(&cfg, &p, "scout"));
    assert!(!authorized(&cfg, &p, "debug"));
    cfg.schedules[0].enabled = false;
    assert!(!authorized(&cfg, &p, "scout"));
}
#[test]
fn invalid_app_inputs_fail_before_admission() {
    for field in [
        json!({"remote_actions":["run","run"]}),
        json!({"remote_actions":["../read"]}),
        json!({"max_tasks":17}),
        json!({"sha256":"../x"}),
        json!({"pages":["https://localhost/"]}),
        json!({"pages":["https://example.org","https://example.org/"]}),
        json!({"delegates":["explore"]}),
        json!({"max_cost_nano_usd":0}),
        json!({"cycle_budget_nano_usd":0}),
        json!({"task_budget_nano_usd":0}),
        json!({"cycle_timeout_secs":0}),
        json!({"cycle_timeout_secs":86401}),
        json!({"human_wait_secs":0}),
        json!({"human_wait_secs":86401}),
        json!({"failure_backoff_secs":0}),
        json!({"failure_backoff_secs":3601}),
    ] {
        let mut p = example();
        let mut spec = serde_json::to_value(&p.app).unwrap();
        spec.as_object_mut()
            .unwrap()
            .extend(field.as_object().unwrap().clone());
        p.app = Some(serde_json::from_value(spec).unwrap());
        assert!(p.validate().is_err(), "{field}");
    }
    let mut p = example();
    p.max_runs = None;
    assert!(p.validate().is_err());
}
#[test]
fn interrupted_reservation_cannot_be_replayed_or_overwrite_last_state() {
    let p = example();
    let mut row = Record::new(&p, at(0));
    row.claim(&p, at(100)).unwrap();
    let key = format!("{PREFIX}audit");
    let mut wire = serde_json::to_value(&row).unwrap();
    wire["app"]["pending"] = json!("run");
    assert!(Record::parse(&key, &wire.to_string()).is_err());
    wire["app"]["tasks"] = json!(1);
    // Legacy reservations predate per-task status and timing.
    wire["app"]["charges"] = json!([{"cycle":1,"task":1,"role":"explore","requests":0,"tokens":0,"cost_nano_usd":0,"incomplete":true}]);
    wire["app"]["state"] = json!({"last":12});
    let mut row = Record::parse(&key, &wire.to_string()).unwrap();
    row.settle(at(105), ledger::Outcome::Interrupted, "restart".into())
        .unwrap();
    let stored = serde_json::to_value(row.app.as_ref().unwrap()).unwrap();
    assert!(stored["pending"].is_null());
    assert_eq!(stored["incomplete"], true);
    assert_eq!(stored["charges"][0]["outcome"], "interrupted");
    assert!(stored["charges"][0].get("elapsed_ms").is_none());
    assert_eq!(stored["state"]["last"], 12);
    assert!(row.finished(&p));
}

#[test]
fn interrupted_direct_check_does_not_taint_provider_usage() {
    let p = example();
    let mut row = Record::new(&p, at(0));
    row.claim(&p, at(100)).unwrap();
    let mut wire = serde_json::to_value(&row).unwrap();
    wire["app"]["pending"] = json!("read");
    wire["app"]["checks"] = json!(1);
    let mut row = Record::parse(&format!("{PREFIX}audit"), &wire.to_string()).unwrap();
    row.settle(at(105), ledger::Outcome::Interrupted, "restart".into())
        .unwrap();
    let stored = serde_json::to_value(row.app.unwrap()).unwrap();
    assert_eq!(stored["tasks"], 0);
    assert_eq!(stored["incomplete"], false);
    assert!(stored["pending"].is_null());
}

#[tokio::test]
async fn app_changes_are_atomic_deduplicated_and_survive_reload() {
    use nuo_app_sdk::{Finding, Priority};
    use nuo_persistence::config::{Notify, Tracking};
    let mut p = example();
    p.every_secs = Some(60);
    p.max_runs = Some(4);
    p.tracking = Some(Tracking {
        notify: Notify::All,
    });
    p.validate().unwrap();
    let (_dir, db) = db();
    let item = |summary: &str| Finding {
        key: "release".into(),
        summary: summary.into(),
        url: "https://docs.example.org/".into(),
        priority: Priority::Normal,
    };
    let mut cursor = Cursor::load(&db, &p).await.unwrap();
    for (i, findings) in [
        vec![item("one")],
        vec![item("one")],
        vec![item("two"), item("invalid")],
        vec![item("two")],
    ]
    .into_iter()
    .enumerate()
    {
        let now = at(100 + i as i64 * 60);
        cursor.record.claim(&p, now).unwrap();
        cursor
            .record
            .finish_app(
                &p,
                now,
                app::End::Commit {
                    state: json!(i),
                    report: "Never forward this private report".into(),
                    success: true,
                    findings,
                    structured: None,
                },
            )
            .unwrap();
        cursor.commit(&db).await.unwrap();
        cursor = Cursor::load(&db, &p).await.unwrap();
        let row = &cursor.record;
        assert_eq!(row.alerts.len(), if i == 3 { 2 } else { 1 });
        assert_eq!(
            row.app.as_ref().unwrap().state,
            json!(if i == 2 { 1 } else { i })
        );
        assert_eq!(
            row.history[0].outcome,
            if i == 2 {
                Outcome::Failed
            } else {
                Outcome::Succeeded
            }
        );
        assert_eq!(
            row.latest_change.as_ref().unwrap().attempt,
            if i == 3 { 4 } else { 1 }
        );
        assert!(
            !serde_json::to_string(&row.alerts)
                .unwrap()
                .contains("private")
        );
    }
}

#[test]
fn backoff_survives_reload_without_clock_drift_or_replaying_claims() {
    let mut p = example();
    p.every_secs = Some(60);
    p.max_runs = Some(5);
    p.app.as_mut().unwrap().failure_backoff_secs = Some(90);
    p.validate().unwrap();
    let mut row = Record::new(&p, at(0));
    for (start, outcome, next) in [
        (100, Outcome::Failed, 192),
        (192, Outcome::TimedOut, 374),
        (374, Outcome::Interrupted, 736),
    ] {
        row.claim(&p, at(start)).unwrap();
        row.settle(at(start + 2), outcome, "test".into()).unwrap();
        row = Record::parse(
            &format!("{PREFIX}audit"),
            &serde_json::to_string(&row).unwrap(),
        )
        .unwrap();
        assert_eq!(row.due(&p), Some(at(next)));
        assert!(row.claim(&p, at(next - 1)).is_err());
    }
    row.claim(&p, at(736)).unwrap();
    assert_eq!(row.active.as_ref().unwrap().due, at(700));
    row.settle(at(737), Outcome::Succeeded, "ok".into())
        .unwrap();
    assert_eq!(row.due(&p), Some(at(760)));
    assert_eq!(row.attempts, 4);
}

#[test]
fn change_failure_does_not_reconsume_event_or_bypass_backoff() {
    let mut p = example();
    p.at = None;
    p.on_change = Some("source".into());
    p.cooldown_secs = Some(60);
    p.max_runs = Some(3);
    p.app.as_mut().unwrap().failure_backoff_secs = Some(120);
    p.validate().unwrap();
    let mut row = Record::new(&p, at(0));
    row.claim_event(&p, ledger::EventId::Change(1), at(100))
        .unwrap();
    row.settle(at(101), Outcome::Failed, "test".into()).unwrap();
    assert!(
        row.claim_event(&p, ledger::EventId::Change(2), at(161))
            .is_err()
    );
    assert!(
        row.claim_event(&p, ledger::EventId::Change(1), at(221))
            .is_err()
    );
    row.claim_event(&p, ledger::EventId::Change(2), at(221))
        .unwrap();
    assert_eq!(row.attempts, 2);
}

#[tokio::test]
async fn per_cycle_structured_reports_survive_later_state_overwrites() {
    use nuo_protocol::plugin::report::{
        Conclusion, EvidenceRecord, EvidenceStatus, ReceiptStatus, WORKFLOW_REPORT_VERSION,
        WorkflowReport,
    };
    let mut p = example();
    p.every_secs = Some(60);
    p.max_runs = Some(2);
    p.validate().unwrap();
    let (_dir, db) = db();
    let mut cursor = Cursor::load(&db, &p).await.unwrap();

    let make_report = |cycle: u64, value: &str, status: EvidenceStatus| WorkflowReport {
        version: WORKFLOW_REPORT_VERSION,
        cycle,
        deferred: false,
        review_required: status != EvidenceStatus::Verified,
        milestone: None,
        summary: Some(format!("Cycle {cycle}: {value}")),
        conclusions: vec![Conclusion {
            key: "version".into(),
            value: (status == EvidenceStatus::Verified).then(|| value.into()),
            status,
            changed: status == EvidenceStatus::Verified,
            evidence_cycle: cycle,
            reason: (status != EvidenceStatus::Verified).then(|| "disputed".into()),
            evidence: vec![EvidenceRecord {
                source: "docs".into(),
                publisher: Some("project".into()),
                url: "https://one.example/a".into(),
                quote: Some(value.into()),
                quote_verified: true,
                receipt_status: ReceiptStatus::Confirmed,
                receipt_digest: Some("a".repeat(64)),
                observed_at: 100 + cycle as i64 * 60,
                reason: None,
                owner_only: false,
            }],
            owner_only: false,
        }],
        diagnostics: vec![],
    };

    cursor.record.claim(&p, at(100)).unwrap();
    cursor
        .record
        .finish_app(
            &p,
            at(105),
            app::End::Commit {
                state: json!({"facts":{"version":"1.85.0"}}),
                report: "cycle 1".into(),
                success: true,
                findings: vec![],
                structured: Some(make_report(1, "1.85.0", EvidenceStatus::Verified)),
            },
        )
        .unwrap();
    cursor.commit(&db).await.unwrap();

    cursor.record.claim(&p, at(160)).unwrap();
    cursor
        .record
        .finish_app(
            &p,
            at(165),
            app::End::Commit {
                state: json!({"facts":{}}),
                report: "cycle 2 conflict".into(),
                success: false,
                findings: vec![],
                structured: Some(make_report(2, "1.86.0", EvidenceStatus::Conflict)),
            },
        )
        .unwrap();
    cursor.commit(&db).await.unwrap();

    let reloaded = Cursor::load(&db, &p).await.unwrap().record;
    assert_eq!(reloaded.history.len(), 2);
    // Latest entry is cycle 2 conflict; cycle 1 verified provenance remains intact!
    let latest = reloaded.history[0].structured.as_ref().unwrap();
    assert_eq!(latest.cycle, 2);
    assert_eq!(latest.conclusions[0].status, EvidenceStatus::Conflict);
    let prior = reloaded.history[1].structured.as_ref().unwrap();
    assert_eq!(prior.cycle, 1);
    assert_eq!(prior.conclusions[0].status, EvidenceStatus::Verified);
    assert_eq!(prior.conclusions[0].value.as_deref(), Some("1.85.0"));
    assert_eq!(prior.conclusions[0].evidence[0].observed_at, 160);
    assert!(reloaded.history[0].changed.is_none());
    assert!(reloaded.history[1].changed.is_none());
}

#[tokio::test]
async fn cold_archive_retains_evicted_reports_and_supports_cross_tier_diff_and_safe_export() {
    use nuo_protocol::plugin::{
        history::{ExportFormat, HistoryOperation, HistoryQuery, HistoryResponse},
        report::{
            Conclusion, DiffKind, EvidenceRecord, EvidenceStatus, ReceiptStatus, ReportDiagnostic,
            WORKFLOW_REPORT_VERSION, WorkflowReport,
        },
    };
    let mut p = example();
    p.session = "PRIVATE_SESSION_SECRET_99".into();
    p.every_secs = Some(60);
    p.max_runs = Some(20);
    p.validate().unwrap();
    let (_dir, db) = db();
    let mut cursor = Cursor::load(&db, &p).await.unwrap();

    for cycle in 1..=13u64 {
        let value = if cycle <= 5 { "1.85.0" } else { "1.86.0" };
        let status = if cycle == 12 {
            EvidenceStatus::Conflict
        } else {
            EvidenceStatus::Verified
        };
        let mut conclusions = vec![Conclusion {
            key: "version".into(),
            value: (status == EvidenceStatus::Verified).then(|| value.into()),
            status,
            changed: cycle == 1 || cycle == 6,
            evidence_cycle: cycle,
            reason: (status != EvidenceStatus::Verified).then(|| "disputed".into()),
            evidence: vec![EvidenceRecord {
                source: "docs".into(),
                publisher: Some("project".into()),
                url: "https://one.example/a".into(),
                quote: Some(value.into()),
                quote_verified: true,
                receipt_status: ReceiptStatus::Confirmed,
                receipt_digest: Some("a".repeat(64)),
                observed_at: 100 + cycle as i64 * 60,
                reason: None,
                owner_only: false,
            }],
            owner_only: false,
        }];
        if cycle >= 10 && cycle != 12 {
            conclusions.push(Conclusion {
                key: "edition".into(),
                value: Some("2024".into()),
                status: EvidenceStatus::Verified,
                changed: cycle == 10,
                evidence_cycle: cycle,
                reason: None,
                evidence: vec![EvidenceRecord {
                    source: "docs".into(),
                    publisher: Some("project".into()),
                    url: "https://one.example/a".into(),
                    quote: Some("2024".into()),
                    quote_verified: true,
                    receipt_status: ReceiptStatus::Confirmed,
                    receipt_digest: Some("a".repeat(64)),
                    observed_at: 100 + cycle as i64 * 60,
                    reason: None,
                    owner_only: false,
                }],
                owner_only: false,
            });
        }
        let report = WorkflowReport {
            version: WORKFLOW_REPORT_VERSION,
            cycle,
            deferred: false,
            review_required: status != EvidenceStatus::Verified,
            milestone: None,
            summary: Some(format!("Cycle {cycle} summary")),
            conclusions,
            diagnostics: vec![ReportDiagnostic {
                status: EvidenceStatus::Unverified,
                reason: "owner_review_required".into(),
                key: None,
                source: Some("docs".into()),
                publisher: Some("project".into()),
                url: Some("https://unapproved.example/secret-nomination".into()),
                receipt_status: Some(ReceiptStatus::Confirmed),
                observed_at: Some(100 + cycle as i64 * 60),
                owner_only: true,
            }],
        };
        let now = at(100 + cycle as i64 * 60);
        cursor.record.claim(&p, now).unwrap();
        cursor
            .record
            .finish_app(
                &p,
                now,
                app::End::Commit {
                    state: json!({"private_state_secret": "SHOULD_NEVER_EXPORT"}),
                    report: format!("PRIVATE_RAW_TEXT_CYCLE_{cycle}"),
                    success: status == EvidenceStatus::Verified,
                    findings: vec![],
                    structured: Some(report),
                },
            )
            .unwrap();
        cursor.commit(&db).await.unwrap();
    }

    // Hot ledger stays bounded to 10; cycles 1..=3 moved atomically to cold archive.
    let reloaded = Cursor::load(&db, &p).await.unwrap().record;
    assert_eq!(reloaded.history.len(), ledger::HISTORY);
    assert_eq!(reloaded.history.front().unwrap().attempt.number, 13);
    assert_eq!(reloaded.history.back().unwrap().attempt.number, 4);

    struct CountingDbStore<'a> {
        db: &'a nuo_persistence::db::PersistenceHandle,
        value_reads: std::sync::atomic::AtomicUsize,
    }
    impl<'a> CountingDbStore<'a> {
        fn new(db: &'a nuo_persistence::db::PersistenceHandle) -> Self {
            Self {
                db,
                value_reads: std::sync::atomic::AtomicUsize::new(0),
            }
        }
        fn take_reads(&self) -> usize {
            self.value_reads
                .swap(0, std::sync::atomic::Ordering::SeqCst)
        }
    }
    impl history::ArchiveStore for CountingDbStore<'_> {
        fn list_keys(&self, prefix: &str) -> Result<Vec<String>, String> {
            self.db
                .with_reader(|r| r.kv_keys_with_prefix(prefix))
                .map_err(|e| e.to_string())
        }
        fn get_keys(
            &self,
            keys: Vec<String>,
        ) -> Result<std::collections::HashMap<String, String>, String> {
            self.value_reads
                .fetch_add(keys.len(), std::sync::atomic::Ordering::SeqCst);
            self.db
                .with_reader(|r| {
                    let mut map = std::collections::HashMap::new();
                    for k in keys {
                        if let Some(v) = r.get_kv(&k)? {
                            map.insert(k, v);
                        }
                    }
                    Ok(map)
                })
                .map_err(|e| e.to_string())
        }
    }

    let store = CountingDbStore::new(&db);

    // Manage(View) uses keys-only retention + hot-first latest_diff: ZERO cold value reads!
    let (view_ret, view_diff, view_notices) =
        history::view_summary_with_store("audit", Some(&reloaded), &store).unwrap();
    assert_eq!(
        store.take_reads(),
        0,
        "Manage(View) must not read cold values when hot has >=2 structured runs"
    );
    assert_eq!(view_ret.hot_count, 10);
    assert_eq!(view_ret.archived_count, 3);
    assert_eq!(view_ret.corrupt_archived_count, 0);
    assert_eq!(view_ret.oldest_cycle, Some(1));
    assert_eq!(view_ret.newest_cycle, Some(13));
    assert!(view_diff.is_some());
    assert!(view_notices.is_empty());

    let run_query = |operation: HistoryOperation| -> HistoryResponse {
        let raw = history::execute_query_with_store(
            HistoryQuery {
                schedule: "audit".into(),
                operation,
            },
            Some(&reloaded),
            &store,
        )
        .unwrap();
        serde_json::from_str(&raw).unwrap()
    };

    // Unfiltered search fitting inside the hot window does ZERO cold value reads.
    let top5 = run_query(HistoryOperation::Search {
        key: None,
        status: None,
        from_cycle: None,
        to_cycle: None,
        limit: Some(5),
    });
    assert_eq!(top5.runs.len(), 5);
    assert_eq!(store.take_reads(), 0);

    // Full search loads all 13 runs (3 cold reads).
    let all = run_query(HistoryOperation::Search {
        key: None,
        status: None,
        from_cycle: None,
        to_cycle: None,
        limit: Some(50),
    });
    assert_eq!(all.retention.hot_count, 10);
    assert_eq!(all.retention.archived_count, 3);
    assert_eq!(all.retention.oldest_cycle, Some(1));
    assert_eq!(all.retention.newest_cycle, Some(13));
    assert_eq!(all.runs.len(), 13);
    assert_eq!(store.take_reads(), 3);

    // Search across hot + cold archive for status=Conflict finds cycle 12.
    let conflicts = run_query(HistoryOperation::Search {
        key: Some("version".into()),
        status: Some(EvidenceStatus::Conflict),
        from_cycle: Some(1),
        to_cycle: Some(13),
        limit: Some(10),
    });
    assert_eq!(conflicts.runs.len(), 1);
    assert_eq!(conflicts.runs[0].attempt, 12);
    let _ = store.take_reads();

    // Cross-tier diff (archived cycle 1 -> hot cycle 13) reads ONLY 1 cold key!
    let diff_resp = run_query(HistoryOperation::Diff {
        from_cycle: Some(1),
        to_cycle: Some(13),
    });
    assert_eq!(
        store.take_reads(),
        1,
        "Targeted Diff(1, 13) should point-read only cycle 1"
    );
    let diff = diff_resp.diff.expect("cross-tier diff");
    assert_eq!(diff.from_cycle, 1);
    assert_eq!(diff.to_cycle, 13);
    assert!(
        diff.entries
            .iter()
            .any(|e| e.key == "version" && e.kind == DiffKind::Changed)
    );
    assert!(
        diff.entries
            .iter()
            .any(|e| e.key == "edition" && e.kind == DiffKind::Added)
    );

    // Single-cycle archived export reads ONLY 1 cold key!
    let single = run_query(HistoryOperation::Export {
        format: ExportFormat::Markdown,
        cycle: Some(2),
        from_cycle: None,
        to_cycle: None,
        verified_only: false,
    });
    assert_eq!(store.take_reads(), 1);
    assert_eq!(single.export.unwrap().cycles, vec![2]);

    // Permission-filtered export (Markdown & JSON) never leaks private session, state, raw text, or owner_only items.
    for format in [ExportFormat::Markdown, ExportFormat::Json] {
        let exported = run_query(HistoryOperation::Export {
            format,
            cycle: None,
            from_cycle: Some(1),
            to_cycle: Some(13),
            verified_only: false,
        });
        let doc = exported.export.expect("export payload");
        assert_eq!(doc.cycles.len(), 13);
        assert!(!doc.truncated);
        assert!(doc.content.contains("1.85.0") && doc.content.contains("1.86.0"));
        for secret in [
            "PRIVATE_SESSION_SECRET_99",
            "SHOULD_NEVER_EXPORT",
            "PRIVATE_RAW_TEXT_CYCLE_",
            "unapproved.example",
            "secret-nomination",
        ] {
            assert!(
                !doc.content.contains(secret),
                "export leaked {secret} in:\n{}",
                doc.content
            );
        }
    }

    // Verified-only export excludes conflict cycle 12 and includes "unverified_entries" in redacted.
    let verified_export = run_query(HistoryOperation::Export {
        format: ExportFormat::Json,
        cycle: None,
        from_cycle: Some(1),
        to_cycle: Some(13),
        verified_only: true,
    })
    .export
    .expect("verified-only export");
    assert_eq!(verified_export.cycles.len(), 12);
    assert!(!verified_export.cycles.contains(&12));
    assert!(
        verified_export
            .redacted
            .iter()
            .any(|r| r == "unverified_entries")
    );

    // Corrupt a single cold archive row (cycle 2): Manage(View) and Search MUST stay
    // available and explicitly report the damaged entry instead of locking out the owner.
    db.set_kv(ledger::archive_key("audit", 2), "{corrupt json".into())
        .await
        .unwrap();
    let (resilient_ret, resilient_diff, _) =
        history::view_summary_with_store("audit", Some(&reloaded), &store).unwrap();
    assert!(resilient_diff.is_some());
    assert_eq!(resilient_ret.hot_count, 10);

    let after_corrupt = run_query(HistoryOperation::Search {
        key: None,
        status: None,
        from_cycle: None,
        to_cycle: None,
        limit: Some(50),
    });
    assert_eq!(after_corrupt.runs.len(), 12);
    assert_eq!(after_corrupt.retention.corrupt_archived_count, 1);
    assert_eq!(after_corrupt.retention.archived_count, 2);

    // Explicit Diff targeting the damaged archived cycle 2 fails loudly (never trusts corrupt data).
    let err = history::execute_query_with_store(
        HistoryQuery {
            schedule: "audit".into(),
            operation: HistoryOperation::Diff {
                from_cycle: Some(2),
                to_cycle: Some(13),
            },
        },
        Some(&reloaded),
        &store,
    )
    .unwrap_err();
    assert!(err.contains("invalid archived schedule report"), "{err}");

    // Export truncation indicator: seed 55 retained runs and export the full range.
    let mut wide_p = example();
    wide_p.id = "wide".into();
    wide_p.every_secs = Some(60);
    wide_p.max_runs = Some(60);
    wide_p.validate().unwrap();
    let mut wide_cursor = Cursor::load(&db, &wide_p).await.unwrap();
    for cycle in 1..=55u64 {
        let now = at(100 + cycle as i64 * 60);
        let report = WorkflowReport {
            version: WORKFLOW_REPORT_VERSION,
            cycle,
            deferred: false,
            review_required: false,
            milestone: None,
            summary: Some(format!("Wide {cycle}")),
            conclusions: vec![Conclusion {
                key: "version".into(),
                value: Some(format!("1.{cycle}.0")),
                status: EvidenceStatus::Verified,
                changed: true,
                evidence_cycle: cycle,
                reason: None,
                evidence: vec![EvidenceRecord {
                    source: "docs".into(),
                    publisher: Some("project".into()),
                    url: "https://one.example/a".into(),
                    quote: Some(format!("1.{cycle}.0")),
                    quote_verified: true,
                    receipt_status: ReceiptStatus::Confirmed,
                    receipt_digest: Some("a".repeat(64)),
                    observed_at: 100 + cycle as i64 * 60,
                    reason: None,
                    owner_only: false,
                }],
                owner_only: false,
            }],
            diagnostics: vec![],
        };
        wide_cursor.record.claim(&wide_p, now).unwrap();
        wide_cursor
            .record
            .finish_app(
                &wide_p,
                now,
                app::End::Commit {
                    state: json!({}),
                    report: format!("wide {cycle}"),
                    success: true,
                    findings: vec![],
                    structured: Some(report),
                },
            )
            .unwrap();
        wide_cursor.commit(&db).await.unwrap();
    }
    let wide_reloaded = Cursor::load(&db, &wide_p).await.unwrap().record;
    let wide_resp: HistoryResponse = serde_json::from_str(
        &history::execute_query_with_store(
            HistoryQuery {
                schedule: "wide".into(),
                operation: HistoryOperation::Export {
                    format: ExportFormat::Markdown,
                    cycle: None,
                    from_cycle: Some(1),
                    to_cycle: Some(55),
                    verified_only: false,
                },
            },
            Some(&wide_reloaded),
            &store,
        )
        .unwrap(),
    )
    .unwrap();
    let wide_doc = wide_resp.export.unwrap();
    assert!(wide_doc.truncated);
    assert_eq!(wide_doc.cycles.len(), 50);
    assert_eq!(wide_doc.cycles[0], 6);
    assert_eq!(wide_doc.cycles[49], 55);
    assert!(wide_doc.content.contains("Truncated"));
}
