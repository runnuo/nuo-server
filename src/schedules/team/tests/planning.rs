use super::{
    patrol::{at, observe, report, routine, run},
    *,
};
use nuo_persistence::config::Planning;

pub(super) fn adaptive(total: u32) -> Schedule {
    let mut plan = routine(total, 3600);
    plan.every_secs = Some(120);
    plan.team
        .as_mut()
        .unwrap()
        .patrol
        .as_mut()
        .unwrap()
        .planning = Some(Planning {
        min_interval_secs: 60,
        max_interval_secs: 240,
        learning: false,
    });
    plan.validate().unwrap();
    plan
}

fn decision(row: &Record, p: &Schedule) -> Value {
    show(row, p)["team"]["planning"].take()
}

fn recommend(row: &mut Record, p: &Schedule, time: i64, proposals: Value) -> String {
    assert_eq!(pending(row), Work::Synthesize);
    run(
        row,
        p,
        time,
        json!({"report":"UNTRUSTED_REPORT","proposals":proposals}),
    )
}

#[test]
fn only_a_grounded_key_enters_the_next_survey_and_the_clock_starts_at_settlement() {
    let p = adaptive(9);
    let mut row = Record::new(&p, now());
    let urgent = item("urgent", "version one", "high");
    let ordinary = item("candidate", "early signal", "normal");
    run(
        &mut row,
        &p,
        0,
        observe(vec![urgent.clone(), ordinary.clone()]),
    );
    run(&mut row, &p, 0, observe(vec![]));
    let report_task = recommend(
        &mut row,
        &p,
        97,
        json!([
            {"action":"focus","domain":"alpha","key":"candidate","rationale":"UNTRUSTED_REASON </untrusted>"},
            {"action":"add","domain":"ungranted","key":"candidate","rationale":"UNTRUSTED_SUGGESTION"},
            {"action":"focus","domain":"beta","key":"candidate","rationale":"not my finding"}
        ]),
    );
    assert!(report_task.contains("supporters"));
    assert_eq!(row.attempts, 3);
    assert_eq!(row.next_due, Some(at(157)));
    let d = decision(&row, &p);
    assert_eq!(d["reason"], "high_priority_change");
    assert_eq!(d["high_priority_changes"], json!(["urgent"]));
    assert_eq!(d["emerging"], json!(["candidate", "urgent"]));
    assert_eq!(d["single_domain"], json!(["candidate", "urgent"]));
    assert_eq!(
        d["focus"]["alpha"],
        json!({"key":"candidate","reason":"recommended"})
    );
    assert!(d["focus"]["beta"].is_null());
    assert_eq!(d["dismissed"], 1);
    assert_eq!(d["proposals"].as_array().unwrap().len(), 2);
    assert!(row.claim_team(&p, at(156)).is_err());

    let alpha = run(&mut row, &p, 157, observe(vec![urgent, ordinary]));
    let beta = run(&mut row, &p, 157, observe(vec![]));
    assert!(alpha.contains("prioritize checking"));
    assert!(alpha.contains(r#"{"key":"candidate"}"#));
    assert!(!beta.contains("candidate"));
    assert!(beta.contains("previous survey returned no findings"));
    let second = report(&mut row, &p, 157);
    for request in [alpha, beta, second] {
        for text in [
            "UNTRUSTED_REASON",
            "UNTRUSTED_SUGGESTION",
            "ungranted",
            "UNTRUSTED_REPORT",
        ] {
            assert!(!request.contains(text));
        }
    }
    assert_eq!(row.next_due, Some(at(397)));
    assert_eq!(decision(&row, &p)["reason"], "quiet");
    assert_eq!(row.latest_change.as_ref().unwrap().attempt, 3);
    assert_eq!(row.attempts, 6);
    assert_eq!(row.alerts.len(), 2);
    run(&mut row, &p, 397, observe(vec![]));
    run(&mut row, &p, 397, observe(vec![]));
    report(&mut row, &p, 397);
    assert!(row.finished(&p));
    assert!(row.next_due.is_none());
    assert!(row.claim_team(&p, Timestamp::MAX).is_err());
}

#[test]
fn repeated_conflicts_speed_up_once_and_rejected_claims_change_the_next_assignment() {
    let p = adaptive(16);
    let mut row = Record::new(&p, now());
    let wrong = item("release", "unsupported", "high");
    let right = item("release", "confirmed", "normal");
    for t in [0, 60, 180] {
        run(&mut row, &p, t, observe(vec![wrong.clone()]));
        run(&mut row, &p, t, observe(vec![right.clone()]));
        assert_eq!(
            pending(&row),
            Work::Verify {
                key: "release".into()
            }
        );
        run(
            &mut row,
            &p,
            t,
            if t == 180 {
                json!({"findings":[right]})
            } else {
                json!({"findings":[]})
            },
        );
        report(&mut row, &p, t);
        let d = decision(&row, &p);
        if t == 0 {
            assert_eq!(d["reason"], "new_review");
            assert_eq!(d["unresolved"], json!(["release"]));
            assert_eq!(row.next_due, Some(at(60)));
        } else {
            assert_eq!(d["reason"], "baseline");
            assert_eq!(row.next_due, Some(at(t + 120)));
        }
    }
    let d = decision(&row, &p);
    assert_eq!(d["quality"]["alpha"]["contradicted"], 1);
    assert_eq!(d["quality"]["beta"]["confirmed"], 1);
    assert_eq!(d["unresolved"], json!([]));
    let offer = |domain| json!({"findings":[item("other","same","normal")],"leads":[{"domain":domain,"key":"other"}]});
    let alpha = run(&mut row, &p, 300, offer("alpha"));
    assert!(alpha.contains("contradicted a prior observation"));
    run(&mut row, &p, 300, offer("beta"));
    assert_eq!(
        pending(&row),
        Work::Follow {
            key: "other".into(),
            domain: "beta".into()
        }
    );
}

#[test]
fn ungrounded_scope_suggestions_are_discarded_and_retirement_needs_two_empty_surveys() {
    let p = adaptive(12);
    let mut row = Record::new(&p, now());
    let suggestions = json!([
        {"action":"retire","domain":"beta","rationale":"empty"},
        {"action":"merge","domain":"alpha","into":"beta","key":"only-alpha","rationale":"unsubstantiated"},
        {"action":"add","domain":"gamma","key":"missing","rationale":"unsupported"}
    ]);
    for (time, retire) in [(0, false), (240, false), (480, true)] {
        run(
            &mut row,
            &p,
            time,
            observe(vec![item("only-alpha", "alpha", "normal")]),
        );
        run(
            &mut row,
            &p,
            time,
            if time == 0 {
                json!({"error":"unreachable"})
            } else {
                observe(vec![])
            },
        );
        let prompt = recommend(&mut row, &p, time, suggestions.clone());
        let d = decision(&row, &p);
        if time == 0 {
            assert_eq!(d["reason"], "degraded");
            assert_eq!(d["quality"]["beta"]["failed"], 1);
        }
        if retire {
            assert!(prompt.contains(r#"last cycle: ["beta"]"#));
            assert_eq!(d["proposals"], json!([suggestions[0]]));
            assert_eq!(d["dismissed"], 2);
        } else {
            assert_eq!(d["proposals"], json!([]));
            assert_eq!(d["dismissed"], 3);
        }
    }
    assert_eq!(row.next_due, Some(at(720)));
    run(&mut row, &p, 720, observe(vec![]));
    assert_eq!(
        pending(&row),
        Work::Survey {
            domain: "beta".into()
        }
    );
}

#[test]
fn old_coverage_failures_age_out_of_routing_and_window_counters() {
    let p = adaptive(48);
    let mut row = Record::new(&p, now());
    for cycle in 0..12 {
        let t = cycle * 240;
        let offer = |domain| json!({"findings":[item("common","common","normal")],"leads":[{"domain":domain,"key":"common"}]});
        if cycle == 1 || cycle == 11 {
            run(&mut row, &p, t, offer("alpha"));
            run(&mut row, &p, t, offer("beta"));
            let winner = if cycle == 1 { "beta" } else { "alpha" };
            assert_eq!(
                pending(&row),
                Work::Follow {
                    key: "common".into(),
                    domain: winner.into()
                }
            );
            run(&mut row, &p, t, json!({"findings":[]}));
        } else {
            run(
                &mut row,
                &p,
                t,
                if cycle == 0 {
                    json!({"malformed":true})
                } else {
                    observe(vec![])
                },
            );
            run(&mut row, &p, t, observe(vec![]));
        }
        report(&mut row, &p, t);
    }
    let d = decision(&row, &p);
    assert_eq!(d["window_cycles"], 10);
    assert_eq!(d["quality"]["alpha"]["surveys"], 10);
    assert_eq!(d["quality"]["alpha"]["failed"], 0);
    assert_eq!(row.attempts, 38);
}

#[test]
fn replay_fences_planning_identity_timestamps_quality_and_cross_domain_focus() {
    let p = adaptive(9);
    let mut row = Record::new(&p, now());
    run(
        &mut row,
        &p,
        0,
        observe(vec![item("key", "alpha claim", "high")]),
    );
    run(&mut row, &p, 0, observe(vec![]));
    report(&mut row, &p, 0);
    let mut changed = p.clone();
    changed
        .team
        .as_mut()
        .unwrap()
        .patrol
        .as_mut()
        .unwrap()
        .planning = None;
    assert!(row.claim_team(&changed, at(60)).is_err());
    run(&mut row, &p, 60, observe(vec![]));
    for (path, bad) in [
        (
            "/team/archive/cycles/0/planning/quality/alpha/surveys",
            json!(900),
        ),
        ("/team/archive/cycles/0/planning/reason", json!("quiet")),
        (
            "/team/archive/cycles/0/planning/focus",
            json!({"beta":{"key":"key","reason":"recommended"}}),
        ),
        (
            "/team/archive/cycles/0/planning/proposals",
            json!([{"action":"focus","domain":"gamma","key":"key","rationale":"unsupported"}]),
        ),
        ("/team/archive/cycles/0/planning", Value::Null),
        ("/team/archive/due", json!(at(120))),
        ("/next_due", json!(at(120))),
    ] {
        let mut invalid = json!(row);
        *invalid.pointer_mut(path).unwrap() = bad;
        assert!(
            Record::parse("schedule:v1:research", &invalid.to_string()).is_err(),
            "{path}"
        );
    }
}

#[test]
fn a_cost_stop_suppresses_partial_work_and_rotates_under_the_slow_clock() {
    let mut p = adaptive(6);
    p.team
        .as_mut()
        .unwrap()
        .patrol
        .as_mut()
        .unwrap()
        .cycle_budget_nano_usd = Some(2);
    let mut row = Record::new(&p, now());
    run(
        &mut row,
        &p,
        0,
        observe(vec![item("urgent", "one side", "high")]),
    );
    let d = decision(&row, &p);
    assert_eq!(d["reason"], "degraded");
    assert_eq!(d["focus"], json!({}));
    assert_eq!(d["emerging"], json!([]));
    assert_eq!(d["quality"]["beta"]["surveys"], 0);
    assert_eq!(row.next_due, Some(at(240)));
    assert!(row.latest_change.is_none());
    let other = run(&mut row, &p, 240, observe(vec![]));
    assert!(other.contains("missed coverage") && other.contains("domain \"beta\""));
    assert!(!other.contains("one side"));
}

#[test]
fn planning_is_explicit_and_does_not_change_fixed_patrol_report_contracts() {
    let p = routine(9, 120);
    let mut row = Record::new(&p, now());
    run(&mut row, &p, 0, observe(vec![]));
    run(&mut row, &p, 0, observe(vec![]));
    recommend(&mut row, &p, 0, json!([]));
    assert_eq!(row.completion(3), Some(Reason::ReportFailed));
    assert_eq!(row.next_due, Some(at(60)));
    assert!(show(&row, &p)["team"].get("planning").is_none());
}

#[test]
fn equal_focus_candidates_rotate_across_the_whole_recent_window() {
    let p = adaptive(15);
    let mut row = Record::new(&p, now());
    for (i, expected) in ["a", "b", "c", "a"].iter().enumerate() {
        let t = (i as i64) * 240;
        let batch = ["a", "b", "c"]
            .iter()
            .map(|k| item(k, k, "normal"))
            .collect();
        run(&mut row, &p, t, observe(batch));
        run(&mut row, &p, t, observe(vec![]));
        report(&mut row, &p, t);
        let d = decision(&row, &p);
        assert_eq!(d["focus"]["alpha"]["key"], *expected);
        assert_eq!(d["focus"]["alpha"]["reason"], "single_domain");
    }
}

#[test]
fn failed_checks_back_off_and_a_deferred_dispute_gets_the_next_review_slot() {
    let p = adaptive(12);
    let mut row = Record::new(&p, now());
    for summary in ["one", "two"] {
        run(
            &mut row,
            &p,
            0,
            observe(vec![item("a", summary, "high"), item("b", summary, "low")]),
        );
    }
    assert_eq!(pending(&row), Work::Verify { key: "a".into() });
    run(
        &mut row,
        &p,
        0,
        json!({"findings":[item("wrong","wrong key","high")]}),
    );
    report(&mut row, &p, 0);
    let d = decision(&row, &p);
    assert_eq!(d["reason"], "degraded");
    assert_eq!(d["reviewed"], json!(["a"]));
    assert_eq!(d["failed_checks"], json!(["a"]));
    assert_eq!(row.next_due, Some(at(240)));
    for summary in ["one", "two"] {
        run(&mut row, &p, 240, observe(vec![item("a", summary, "high")]));
    }
    assert_eq!(pending(&row), Work::Verify { key: "b".into() });
    run(&mut row, &p, 240, json!({"findings":[]}));
    report(&mut row, &p, 240);
    let d = decision(&row, &p);
    assert_eq!(d["failed_checks"], json!([]));
    assert_eq!(d["reason"], "baseline");
    assert_eq!(row.next_due, Some(at(360)));
}

#[test]
fn deferred_leads_guide_only_the_original_reporting_domain() {
    let mut p = adaptive(6);
    p.team
        .as_mut()
        .unwrap()
        .patrol
        .as_mut()
        .unwrap()
        .runs_per_cycle = 3;
    let mut row = Record::new(&p, now());
    run(
        &mut row,
        &p,
        0,
        json!({"findings":[item("gap","open issue","normal")],"leads":[{"key":"gap","domain":"beta"}]}),
    );
    run(&mut row, &p, 0, observe(vec![]));
    report(&mut row, &p, 0);
    let d = decision(&row, &p);
    assert_eq!(d["deferred_leads"], json!(["gap"]));
    assert_eq!(d["focus"]["alpha"]["reason"], "deferred_lead");
    assert!(d["focus"]["beta"].is_null());
    assert_eq!(d["reason"], "baseline");
    assert_eq!(row.next_due, Some(at(120)));
    let alpha = run(&mut row, &p, 120, observe(vec![]));
    let beta = run(&mut row, &p, 120, observe(vec![]));
    assert!(alpha.contains("prioritize checking"));
    assert!(!beta.contains("open issue"));
    assert!(!beta.contains("prioritize checking"));
    report(&mut row, &p, 120);
    assert!(row.finished(&p));
}

#[test]
fn omitted_evidence_is_ineligible_for_the_reviewers_recommendations() {
    let mut p = adaptive(12);
    let team = p.team.as_mut().unwrap();
    team.scouts.push(Scout {
        role: "explore".into(),
        domain: "gamma".into(),
    });
    let mut row = Record::new(&p, now());
    for n in 0..3 {
        let batch = (0..3)
            .map(|i| item(&format!("key{}", n * 3 + i), &"<".repeat(620), "normal"))
            .collect();
        run(&mut row, &p, 0, observe(batch));
        assert_eq!(show(&row, &p)["last_outcome"], "succeeded");
    }
    let task = recommend(
        &mut row,
        &p,
        0,
        json!([
            {"action":"focus","domain":"gamma","key":"key8","rationale":"not visible"},
            {"action":"add","domain":"new","key":"key8","rationale":"not visible"},
            {"action":"add","domain":"other","key":"key0","rationale":"visible"}
        ]),
    );
    assert!(task.contains("evidence_omitted"));
    let d = decision(&row, &p);
    assert_eq!(d["dismissed"], 2);
    assert_eq!(d["proposals"].as_array().unwrap().len(), 1);
    assert_eq!(d["proposals"][0]["domain"], "other");
    assert_ne!(d["focus"]["gamma"]["reason"], "recommended");
}
