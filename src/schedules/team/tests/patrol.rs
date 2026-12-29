use super::*;
use nuo_persistence::config::Patrol;

pub(super) fn routine(total: u32, ttl: u32) -> Schedule {
    let mut p = plan(4);
    p.max_runs = Some(total);
    p.at = Some(now());
    p.every_secs = Some(60);
    p.team.as_mut().unwrap().patrol = Some(Patrol {
        runs_per_cycle: 4,
        recheck_after_secs: ttl,
        cycle_budget_nano_usd: None,
        total_budget_nano_usd: None,
        planning: None,
    });
    p.validate().unwrap();
    p
}

pub(super) fn at(delta: i64) -> Timestamp {
    Timestamp::from_second(now().as_second() + delta).unwrap()
}

pub(super) fn run(row: &mut Record, p: &Schedule, delta: i64, answer: Value) -> String {
    run_with_votes(row, p, delta, answer, &Default::default())
}

pub(super) fn run_with_votes(
    row: &mut Record,
    p: &Schedule,
    delta: i64,
    answer: Value,
    votes: &crate::schedules::signals::Votes,
) -> String {
    let (index, request) = row.claim_with_votes(p, at(delta), votes).unwrap();
    assert!(request.meter.is_some());
    *row = restored(row);
    row.finish_team(
        index,
        at(delta),
        Outcome::Succeeded,
        answer.to_string(),
        Some(Usage {
            requests: 1,
            tokens: 8,
            cost_nano_usd: 2,
            incomplete: false,
        }),
    )
    .unwrap();
    *row = restored(row);
    request.prompt
}

pub(super) fn observe(findings: Vec<Value>) -> Value {
    json!({"findings":findings,"leads":[]})
}

pub(super) fn report(row: &mut Record, p: &Schedule, delta: i64) -> String {
    assert_eq!(pending(row), Work::Synthesize);
    run(
        row,
        p,
        delta,
        json!({"report":format!("private report at {delta}")}),
    )
}

#[test]
fn stable_claims_keep_their_recheck_date_and_inconclusive_results_block_late_readers() {
    let p = routine(14, 120);
    let mut row = Record::new(&p, now());
    let claim = item("release", "stable </untrusted> evidence", "normal");
    run(&mut row, &p, 0, observe(vec![claim.clone()]));
    run(&mut row, &p, 0, observe(vec![]));
    report(&mut row, &p, 0);
    let mut higher = claim.clone();
    higher["priority"] = json!("high");
    assert!(row.claim_team(&p, at(59)).is_err());
    let own = run(&mut row, &p, 60, observe(vec![higher]));
    let other = run(&mut row, &p, 60, observe(vec![]));
    assert!(own.contains("stable \\u003c/untrusted> evidence"));
    assert!(!other.contains("untrusted> evidence"));
    assert!(!own.contains("private report"));
    report(&mut row, &p, 60);
    assert_eq!(row.latest_change.as_ref().unwrap().attempt, 3);
    assert!(row.alerts[0].findings.is_empty());
    let view = show(&row, &p);
    let fact = &view["team"]["knowledge"]["release"];
    assert_eq!(fact["observed_at"], json!(at(60)));
    assert_eq!(fact["verified_at"], json!(at(0)));
    let mut update = row.latest_change.clone().unwrap();
    row.team
        .as_ref()
        .unwrap()
        .filter_change(&mut update, at(119));
    assert_eq!(update.findings.len(), 1);
    row.team
        .as_ref()
        .unwrap()
        .filter_change(&mut update, at(120));
    assert!(update.findings.is_empty());

    run(&mut row, &p, 120, observe(vec![claim.clone()]));
    run(&mut row, &p, 120, observe(vec![]));
    assert_eq!(
        pending(&row),
        Work::Verify {
            key: "release".into()
        }
    );
    run(&mut row, &p, 120, json!({"findings":[]}));
    report(&mut row, &p, 120);
    let view = show(&row, &p);
    assert_eq!(view["team"]["knowledge"]["release"]["needs_review"], true);
    assert_eq!(
        view["team"]["board"]["release"]["status"],
        "awaiting_recheck"
    );

    run(&mut row, &p, 180, observe(vec![]));
    run(&mut row, &p, 180, observe(vec![]));
    let corrected = item("release", "independent correction", "high");
    let prompt = run(&mut row, &p, 180, json!({"findings":[corrected]}));
    assert!(prompt.contains("as a reviewer") && prompt.contains("untrusted> evidence"));
    let brief = report(&mut row, &p, 180);
    assert!(brief.contains("historical") && brief.contains("independent correction"));
    let view = show(&row, &p);
    let fact = &view["team"]["knowledge"]["release"];
    assert_eq!(fact["current"], corrected);
    assert_eq!(fact["previous"], claim);
    assert_eq!(fact["verified_at"], json!(at(180)));
    assert_eq!(fact["needs_review"], false);
    assert_eq!(view["team"]["usage"]["tokens"], 112);
    assert_eq!(row.latest_change.unwrap().attempt, 14);
}

#[test]
fn challenge_before_expiry_cannot_become_a_change_or_reach_late_subscribers() {
    let p = routine(8, 10000);
    let mut row = Record::new(&p, now());
    for (time, summary) in [(0, "old"), (60, "challenger")] {
        run(
            &mut row,
            &p,
            time,
            observe(vec![item("key", summary, "normal")]),
        );
        run(&mut row, &p, time, observe(vec![]));
        if time > 0 {
            let req = run(&mut row, &p, time, json!({"findings":[]}));
            assert!(req.contains("old") && req.contains("challenger"));
        }
        report(&mut row, &p, time);
    }
    let mut change = row.latest_change.clone().unwrap();
    assert_eq!(change.attempt, 3);
    row.team
        .as_ref()
        .unwrap()
        .filter_change(&mut change, at(60));
    assert!(change.findings.is_empty());
    assert!(row.finished(&p));
    assert_eq!(row.attempts, 7);
}

#[test]
fn unresolved_conflicts_survive_rollover_and_review_rotates_between_equal_keys() {
    let p = routine(12, 3600);
    let mut row = Record::new(&p, now());
    for (time, key) in [(0, "a"), (60, "b"), (120, "a")] {
        let observations = |summary| {
            observe(vec![
                item("a", summary, "normal"),
                item("b", summary, "normal"),
            ])
        };
        run(&mut row, &p, time, observations("yes"));
        run(
            &mut row,
            &p,
            time,
            if time == 120 {
                observe(vec![])
            } else {
                observations("no")
            },
        );
        assert_eq!(pending(&row), Work::Verify { key: key.into() });
        let req = run(&mut row, &p, time, json!({"findings":[]}));
        assert!(req.contains("\"yes\"") && req.contains("\"no\""));
        report(&mut row, &p, time);
        assert!(row.latest_change.is_none());
        assert_eq!(
            show(&row, &p)["team"]["disputes"]
                .as_object()
                .unwrap()
                .len(),
            2
        );
    }
}

#[test]
fn productive_domains_break_equal_lead_votes_without_displacing_initial_coverage() {
    let p = routine(7, 3600);
    let mut row = Record::new(&p, now());
    run(&mut row, &p, 0, observe(vec![]));
    run(
        &mut row,
        &p,
        0,
        observe(vec![item("first", "reported by beta", "high")]),
    );
    report(&mut row, &p, 128);
    assert_eq!(row.next_due, Some(at(180)));
    assert!(row.claim_team(&p, at(179)).is_err());
    for domain in ["alpha", "beta"] {
        let req = run(
            &mut row,
            &p,
            181,
            json!({"findings":[item("second","common","normal")],"leads":[{"key":"second","domain":domain}]}),
        );
        assert!(req.contains(&format!("domain \"{domain}\"")));
        assert_eq!(req.contains("reported by beta"), domain == "beta");
    }
    assert_eq!(
        pending(&row),
        Work::Follow {
            domain: "beta".into(),
            key: "second".into()
        }
    );
    run(&mut row, &p, 181, json!({"findings":[]}));
    report(&mut row, &p, 181);
    assert_eq!(
        show(&row, &p)["team"]["domain_scores"],
        json!({"alpha":4,"beta":6})
    );
    assert!(row.finished(&p));
}

#[test]
fn rolling_a_full_history_preserves_receipts_usage_and_bounded_knowledge_after_notify_changes() {
    let mut p = routine(40, 3600);
    let mut row = Record::new(&p, now());
    for cycle in 0..13 {
        let time = cycle * 60;
        if cycle == 2 {
            p.tracking.as_mut().unwrap().notify = Notify::Off;
        }
        for domain in 0..2 {
            let batch = (0..3)
                .map(|n| item(&format!("key-{cycle}-{domain}-{n}"), "observed", "normal"))
                .collect();
            run(&mut row, &p, time, observe(batch));
        }
        report(&mut row, &p, time);
        if cycle == 10 {
            assert_eq!(row.alerts.len(), 1);
            assert_eq!(row.alerts[0].attempt, 6);
            assert!(row.completion(3).is_none());
        }
    }
    let view = show(&row, &p);
    assert_eq!(view["team"]["cycles_completed"], 13);
    assert_eq!(view["team"]["cycles"].as_array().unwrap().len(), 10);
    assert_eq!(view["team"]["knowledge"].as_object().unwrap().len(), 64);
    assert!(view["team"]["knowledge"]["key-0-0-0"].is_null());
    assert_eq!(view["team"]["usage"]["requests"], 39);
    assert!(row.alerts.is_empty());
    assert!(row.finished(&p));
}

#[test]
fn replay_rejects_drift_in_checkpoint_clock_usage_notifications_or_plan_identity() {
    let mut p = routine(10, 3600);
    let mut row = Record::new(&p, now());
    run(
        &mut row,
        &p,
        0,
        observe(vec![item("first", "stable", "high")]),
    );
    run(&mut row, &p, 0, observe(vec![]));
    report(&mut row, &p, 0);
    run(&mut row, &p, 60, observe(vec![]));
    for (pointer, bad) in [
        ("/team/archive/cycles/0/due", json!(at(4))),
        ("/team/archive/usage/requests", json!(0)),
        ("/team/archive/knowledge/first/domains/0", json!("outsider")),
        ("/team/archive/survey_start", json!(99)),
        ("/latest_change/findings/0/summary", json!("altered")),
        ("/alerts/0/findings/0/summary", json!("altered")),
    ] {
        let mut changed = json!(row);
        *changed.pointer_mut(pointer).unwrap() = bad;
        assert!(
            Record::parse("schedule:v1:research", &changed.to_string()).is_err(),
            "{pointer}"
        );
    }
    p.team
        .as_mut()
        .unwrap()
        .patrol
        .as_mut()
        .unwrap()
        .total_budget_nano_usd = Some(10);
    assert!(!row.matches(&p));
    assert!(row.claim_team(&p, at(60)).is_err());
}

#[test]
fn a_rejected_domain_does_not_inherit_the_winners_private_observation() {
    let p = routine(7, 3600);
    let mut row = Record::new(&p, now());
    let winner = item("release", "alpha observation", "normal");
    run(&mut row, &p, 0, observe(vec![winner.clone()]));
    run(
        &mut row,
        &p,
        0,
        observe(vec![item("release", "beta objection", "normal")]),
    );
    run(&mut row, &p, 0, json!({"findings":[winner]}));
    report(&mut row, &p, 0);
    let alpha = run(&mut row, &p, 60, observe(vec![]));
    let beta = run(&mut row, &p, 60, observe(vec![]));
    assert!(alpha.contains("alpha observation"));
    assert!(!alpha.contains("beta objection"));
    assert!(!beta.contains("alpha observation"));
    assert!(!beta.contains("beta objection"));
}

#[test]
fn a_full_patrol_brief_keeps_all_statuses_and_stays_within_escaped_context_limits() {
    let p = routine(40, 1);
    let mut state = State::new(&p, now()).unwrap();
    let history = state.archive.as_mut().unwrap();
    let key = |i: usize| format!("k{i:095}");
    let batch = |i: usize, summary: &str| Turn {
        work: Work::Survey {
            domain: format!("domain{i:042}"),
        },
        started: at(60),
        settled: Some(Settlement {
            outcome: Outcome::Succeeded,
            finished: at(60),
            reply: Some(Reply::Survey {
                findings: (i..i + 3)
                    .map(|j| serde_json::from_value(item(&key(j), summary, "normal")).unwrap())
                    .collect(),
                leads: (i..i + 3)
                    .map(|j| Lead {
                        key: key(j),
                        domain: "alpha".into(),
                    })
                    .collect(),
            }),
            usage: Some(Usage::default()),
            error: None,
        }),
    };
    let large = "<".repeat(760);
    let prior: Vec<_> = (0..66).step_by(3).map(|i| batch(i, &large)).collect();
    history.update(&Board::from_turns(&prior), now());
    let conflicts: Vec<_> = (66..90)
        .step_by(3)
        .flat_map(|i| [batch(i, &large), batch(i, "different")])
        .collect();
    history.update(&Board::from_turns(&conflicts), now());
    assert_eq!(history.knowledge.len(), 64);
    assert_eq!(history.disputes.len(), 24);
    let current: Vec<_> = (90..114).step_by(3).map(|i| batch(i, &large)).collect();
    let board = state.board(&current);
    let brief = board.brief();
    assert!(brief.replace('<', "\\u003c").len() <= 32 * 1024);
    let data: Value = serde_json::from_str(&brief).unwrap();
    assert_eq!(data["subjects"].as_object().unwrap().len(), 112);
    assert_eq!(data["subjects"][key(12)]["status"], "awaiting_recheck");
    assert_eq!(data["subjects"][key(70)]["status"], "disputed");
    assert_eq!(data["subjects"][key(96)]["status"], "reported");
}
