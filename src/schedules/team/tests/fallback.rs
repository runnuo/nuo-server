use super::{
    patrol::{at, observe, report, routine, run},
    *,
};

#[test]
fn a_failed_synthesis_preserves_only_accepted_evidence_and_no_model_report() {
    let p = plan(4);
    let mut row = first_wave(&p);
    let ordinary = item("stable", "Survey observation", "high");
    for (index, claim) in ["one", "two"].into_iter().enumerate() {
        let mut batch = vec![
            item("release", claim, "high"),
            item("unresolved", claim, "low"),
        ];
        if index == 0 {
            batch.push(ordinary.clone());
        }
        finish(&mut row, index, observe(batch).to_string());
    }
    assert_eq!(
        pending(&row),
        Work::Verify {
            key: "release".into()
        }
    );
    let checked = item("release", "Corrected release", "low");
    let (n, _) = row.claim_team(&p, now()).unwrap();
    finish(&mut row, n, json!({"findings":[checked]}).to_string());
    let (n, _) = row.claim_team(&p, now()).unwrap();
    finish(
        &mut row,
        n,
        json!({"report":"PRIVATE", "invalid":true}).to_string(),
    );

    let view = show(&row, &p);
    let completion = &view["team"]["completion"];
    assert_eq!(view["last_outcome"], "failed");
    assert_eq!(completion["reason"], "report_failed");
    assert!(completion["report"].is_null() && completion["report_attempt"].is_null());
    assert_eq!(
        completion["fallback"],
        json!({
            "source":"accepted_findings", "attempt":4, "as_of":now(),
            "accepted_count":2, "withheld_count":1, "truncated":false,
            "reviewed_keys":["release"], "findings":[checked,ordinary]
        })
    );
    let inbox = view::inbox_item(&row, &row.alerts[0]);
    assert_eq!(inbox["completion"], *completion);
    assert_eq!(inbox["findings"], json!([ordinary, checked]));
    assert!(!inbox.to_string().contains("PRIVATE"));
    assert_eq!(row.attempts, 4);
    assert!(row.claim_team(&p, now()).is_err());
}

#[test]
fn a_quiet_failed_cycle_keeps_its_own_snapshot_across_alert_filtering_and_rollover() {
    let mut p = routine(10, 3600);
    p.tracking.as_mut().unwrap().notify = Notify::High;
    let mut row = Record::new(&p, now());
    let first = item("release", "Earlier release", "normal");
    for t in [0, 60] {
        run(&mut row, &p, t, observe(vec![first.clone()]));
        run(&mut row, &p, t, observe(vec![]));
        if t == 0 {
            report(&mut row, &p, t);
        } else {
            run(&mut row, &p, t, json!({"report":""}));
        }
    }
    assert_eq!(row.latest_change.as_ref().unwrap().attempt, 3);
    let before = view::inbox_item(&row, &row.alerts[0]);
    assert_eq!(before["findings"], json!([]));
    let snapshot = &before["completion"]["fallback"];
    assert_eq!(snapshot["attempt"], 6);
    assert_eq!(snapshot["findings"], json!([first]));
    assert_eq!(show(&row, &p)["team"]["cycles"][0]["fallback"], *snapshot);

    let next = item("release", "Replacement", "high");
    run(&mut row, &p, 120, observe(vec![next.clone()]));
    assert_eq!(view::inbox_item(&row, &row.alerts[0]), before);
    run(&mut row, &p, 120, observe(vec![]));
    run(&mut row, &p, 120, json!({"findings":[next]}));
    report(&mut row, &p, 120);
    assert_eq!(row.latest_change.as_ref().unwrap().attempt, 10);
    assert_eq!(view::inbox_item(&row, &row.alerts[1]), before);
    let team = &show(&row, &p)["team"];
    assert!(team["completion"].get("fallback").is_none());
    assert_eq!(team["cycles"][1]["fallback"], *snapshot);
    assert_eq!(team["usage"]["requests"], 10);
    assert_eq!(team["remaining"], 0);

    let key = format!("{}{}", ledger::PREFIX, p.id);
    let mut raw = json!(row);
    let prior = &mut raw["team"]["archive"]["cycles"][0];
    prior["fallback"]["findings"][0]["summary"] = json!("Replacement");
    assert!(Record::parse(&key, &raw.to_string()).is_err());
    raw["team"]["archive"]["cycles"][0]
        .as_object_mut()
        .unwrap()
        .remove("fallback");
    let legacy = Record::parse(&key, &raw.to_string()).unwrap();
    let unavailable = json!({"source":"unavailable","attempt":6,"as_of":at(60)});
    assert_eq!(
        view::inbox_item(&legacy, &legacy.alerts[1])["completion"]["fallback"],
        unavailable
    );
    assert_eq!(
        show(&legacy, &p)["team"]["cycles"][1]["fallback"],
        unavailable
    );
}

#[test]
fn expiry_and_inconclusive_checks_withhold_evidence_even_after_recovery() {
    let mut p = routine(8, 10);
    p.tracking.as_mut().unwrap().notify = Notify::Off;
    let mut row = Record::new(&p, now());
    run(&mut row, &p, 0, observe(vec![item("a", "old", "high")]));
    run(&mut row, &p, 0, observe(vec![]));
    row.claim_team(&p, now()).unwrap();
    row.interrupt_all(at(10), "PRIVATE").unwrap();
    let mut row = restored(&row);
    let current = show(&row, &p);
    let first = &current["team"]["completion"]["fallback"];
    assert_eq!(current["last_outcome"], "interrupted");
    assert_eq!(first["findings"], json!([]));
    assert_eq!(first["withheld_count"], 1);
    assert!(!first.to_string().contains("PRIVATE"));
    run(&mut row, &p, 60, observe(vec![item("a", "repeat", "high")]));
    run(&mut row, &p, 60, observe(vec![]));
    run(&mut row, &p, 60, json!({"findings":[]}));
    run(&mut row, &p, 60, json!({}));
    let current = show(&row, &p);
    let last = &current["team"]["completion"]["fallback"];
    assert_eq!(last["findings"], json!([]));
    assert_eq!(last["reviewed_keys"], json!([]));
    assert_eq!(last["withheld_count"], 1);
    assert_eq!(current["team"]["cycles"][1]["fallback"], *first);
    assert!(row.alerts.is_empty());
    assert_eq!(row.attempts, 7);
}

#[test]
fn independently_reviewed_results_survive_both_item_and_byte_limits() {
    let mut p = plan(8);
    for domain in ["gamma", "delta", "epsilon", "zeta"] {
        p.team.as_mut().unwrap().scouts.push(Scout {
            domain: domain.into(),
            role: "explore".into(),
        });
    }
    p.validate().unwrap();
    for large in [false, true] {
        let mut row = Record::new(&p, now());
        for n in 0..6 {
            let (i, _) = row.claim_team(&p, now()).unwrap();
            let mut batch = vec![];
            for k in 0..3 {
                let mut f = item(&format!("s{n}-{k}"), "claim", "high");
                if k == 0 && n < 2 {
                    f = item("target", &format!("claim {n}"), "high");
                } else if large {
                    f["summary"] = json!("考".repeat(256));
                    f["url"] = json!(format!("https://example.org/{}", "x".repeat(1800)));
                }
                batch.push(f);
            }
            finish(&mut row, i, observe(batch).to_string());
        }
        let (i, _) = row.claim_team(&p, now()).unwrap();
        let reviewed = item("target", "Reviewed answer", "low");
        finish(&mut row, i, json!({"findings":[reviewed]}).to_string());
        let (i, _) = row.claim_team(&p, now()).unwrap();
        finish(&mut row, i, String::new());
        let snapshot = &show(&row, &p)["team"]["completion"]["fallback"];
        assert_eq!(snapshot["truncated"], true);
        assert_eq!(snapshot["accepted_count"], 17);
        assert_eq!(snapshot["reviewed_keys"], json!(["target"]));
        assert_eq!(snapshot["findings"][0], reviewed);
        let count = snapshot["findings"].as_array().unwrap().len();
        if large {
            assert!(count > 1 && count < 12);
        } else {
            assert_eq!(count, 12);
        }
        assert!(snapshot["findings"].to_string().len() <= 12 * 1024);
    }
}
