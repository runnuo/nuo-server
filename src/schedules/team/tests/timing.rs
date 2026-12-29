use super::{
    patrol::{at, observe, report, run},
    planning::adaptive,
    *,
};

fn settle(row: &mut Record, index: usize, finished: i64, reply: Value, cost_nano_usd: u64) {
    *row = restored(row);
    row.finish_team(
        index,
        at(finished),
        Outcome::Succeeded,
        reply.to_string(),
        Some(Usage {
            requests: 1,
            tokens: 8,
            cost_nano_usd,
            incomplete: false,
        }),
    )
    .unwrap();
    *row = restored(row);
}

#[test]
fn a_paused_wave_checks_focus_at_dispatch_and_dates_verification_at_success() {
    let p = adaptive(7);
    let mut row = Record::new(&p, now());
    let first = item("release", "version one", "high");
    run(&mut row, &p, 0, observe(vec![]));
    run(&mut row, &p, 0, observe(vec![first]));
    report(&mut row, &p, 0);
    assert_eq!(
        show(&row, &p)["team"]["planning"]["focus"]["beta"]["key"],
        "release"
    );

    // The second wave started while beta's focus was fresh. Only beta's
    // dispatch happens after the one-hour evidence lifetime.
    run(&mut row, &p, 60, observe(vec![]));
    let corrected = item("release", "version two", "high");
    let beta = run(&mut row, &p, 4000, observe(vec![corrected.clone()]));
    assert!(beta.contains("domain \"beta\""));
    assert!(beta.contains(r#""expired":true"#));
    assert!(!beta.contains("prioritize checking"));
    assert!(!beta.contains(r#"{"key":"release"}"#));
    assert_eq!(
        pending(&row),
        Work::Verify {
            key: "release".into()
        }
    );

    // Distinguish the review result from both admission and synthesis.
    let (index, _) = row.claim_team(&p, at(4001)).unwrap();
    settle(&mut row, index, 4010, json!({"findings":[corrected]}), 2);
    report(&mut row, &p, 4050);
    let view = show(&row, &p);
    let fact = &view["team"]["knowledge"]["release"];
    assert_eq!(fact["current"], corrected);
    assert_eq!(fact["verified_at"], json!(at(4010)));
    let mut delta = row.latest_change.clone().unwrap();
    assert_eq!(delta.attempt, 7);
    let team = row.team.as_ref().unwrap();
    team.filter_change(&mut delta, at(7609));
    assert_eq!(delta.findings.len(), 1);
    team.filter_change(&mut delta, at(7610));
    assert!(delta.findings.is_empty());
}

#[test]
fn a_cost_cutoff_quarantines_only_challenged_evidence_until_independent_review() {
    let mut p = adaptive(8);
    p.team
        .as_mut()
        .unwrap()
        .patrol
        .as_mut()
        .unwrap()
        .cycle_budget_nano_usd = Some(6);
    let mut row = Record::new(&p, now());
    let old = item("release", "version one", "high");
    let stable = item("docs", "manual available", "normal");
    run(&mut row, &p, 0, observe(vec![old.clone(), stable]));
    run(&mut row, &p, 0, observe(vec![]));
    report(&mut row, &p, 0);
    assert_eq!(row.latest_change.as_ref().unwrap().findings.len(), 2);

    // One survey consumes the entire next cycle's allowance.
    let (index, _) = row.claim_team(&p, at(240)).unwrap();
    let partial = observe(vec![
        item("release", "version two", "high"),
        item("new", "unconfirmed", "normal"),
    ]);
    settle(&mut row, index, 240, partial, 6);
    assert_eq!(row.completion(4), Some(Reason::CycleCostLimit));
    let view = show(&row, &p);
    let facts = &view["team"]["knowledge"];
    assert_eq!(facts["release"]["current"], old);
    assert_eq!(facts["release"]["needs_review"], true);
    assert!(facts["new"].is_null());
    let mut delta = row.latest_change.clone().unwrap();
    assert_eq!(delta.attempt, 3);
    row.team
        .as_ref()
        .unwrap()
        .filter_change(&mut delta, at(240));
    assert_eq!(delta.findings.len(), 1);
    assert_eq!(delta.findings[0].key, "docs");

    // Neither scout repeats the conflict. The checkpoint still requires
    // the reviewer to intervene before the old release becomes eligible.
    run(&mut row, &p, 480, observe(vec![]));
    run(&mut row, &p, 480, observe(vec![]));
    assert_eq!(
        pending(&row),
        Work::Verify {
            key: "release".into()
        }
    );
    let check = run(&mut row, &p, 480, json!({"findings":[]}));
    assert!(check.contains("version one") && check.contains("version two"));
    let mut delta = row.latest_change.clone().unwrap();
    row.team
        .as_ref()
        .unwrap()
        .filter_change(&mut delta, at(480));
    assert_eq!(delta.findings.len(), 1);
    assert_eq!(delta.findings[0].key, "docs");
}
