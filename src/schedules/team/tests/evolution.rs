use super::{
    patrol::{at, observe, report, run},
    planning::adaptive,
    *,
};
use crate::schedules::signals::{AgendaAction, Rating, StrategyAction};
use nuo_persistence::config::{Agenda, Evolution, Strategy};

pub(super) fn target(id: &str, domain: &str) -> Value {
    json!({"id":id,"domain":domain,"weight":1,"objective":format!("Verify the {id} requirement.")})
}

pub(super) fn plan_with(runs: u32, changes: u32) -> Schedule {
    let mut p = adaptive(runs);
    let team = p.team.as_mut().unwrap();
    let patrol = team.patrol.as_mut().unwrap();
    patrol.runs_per_cycle = 5;
    patrol.recheck_after_secs = 86400;
    patrol.planning.as_mut().unwrap().learning = true;
    team.exploration = Some(Default::default());
    team.agenda = Some(Agenda {
        auto_start: true,
        max_probes: 2,
        ..Default::default()
    });
    team.strategy = Some(Strategy {
        max_probes: 4,
        milestones: vec![serde_json::from_value(target("base", "alpha")).unwrap()],
        evolution: Some(Evolution {
            max_changes: changes,
        }),
    });
    p.validate().unwrap();
    p
}

pub(super) fn start() -> i64 {
    Timestamp::now().as_second() - now().as_second() - 5000
}

pub(super) fn facts() -> Value {
    let mut b = item("b", "Packaging change", "normal");
    b["url"] = json!("https://build.example.org/b");
    observe(vec![item("a", "Compiler change", "normal"), b])
}

pub(super) fn edit(action: &str, from: &[&str], to: Vec<Value>) -> Value {
    json!({"action":action,"from":from,"to":to,"keys":["a","b"],
           "rationale":"Independent changes affect the planned checks."})
}
pub(super) fn addition() -> Value {
    edit("add", &[], vec![target("extra", "beta")])
}

pub(super) fn issue() -> Value {
    json!({"question":"Which base version is needed?","keys":["a","b"],"milestone":"base"})
}

pub(super) fn offer(
    row: &mut Record,
    p: &Schedule,
    t: i64,
    revision: Value,
    agenda: Vec<Value>,
) -> String {
    assert_eq!(pending(row), Work::Synthesize);
    run(
        row,
        p,
        t,
        json!({"report":"Requirements changed.","agenda":agenda,"revision":revision}),
    )
}

pub(super) fn first(p: &Schedule, t: i64) -> Record {
    let mut row = Record::new(p, now());
    for _ in 0..2 {
        run(&mut row, p, t, facts());
    }
    row
}

pub(super) fn preview(row: &Record, d: &mut Decisions) -> Value {
    row.strategy_review(d, None).unwrap()
}

pub(super) fn vote(row: &Record, d: &mut Decisions, action: StrategyAction) -> Value {
    let view = preview(row, d);
    let reference = view["revision"]["reference"].as_str().unwrap();
    row.strategy_review(d, Some((reference, action))).unwrap()
}

// Simulate the worker's atomic first claim and reload on each side of settlement.
pub(super) fn survey(row: &mut Record, p: &Schedule, t: i64, d: &Decisions) -> String {
    let (index, dispatch) = row.allocate_team(p, at(t), d, &[]).unwrap();
    *row = restored(row);
    row.finish_team(
        index,
        at(t),
        Outcome::Succeeded,
        facts().to_string(),
        Some(Usage::default()),
    )
    .unwrap();
    *row = restored(row);
    dispatch.prompt + &run(row, p, t, facts())
}

fn sealed(row: &Record, p: &Schedule) -> Value {
    show(row, p)["team"]["cycles"][0]["evolution"]["offer"]["status"].clone()
}

#[test]
fn revision_chain_survives_retiring_every_target_history_eviction_and_restart() {
    let p = plan_with(90, 8);
    let mut t = start();
    let mut row = first(&p, t);
    for (n, (revision, expected)) in [
        (addition(), vec!["base", "extra"]),
        (
            edit(
                "split",
                &["base"],
                vec![target("left", "alpha"), target("right", "beta")],
            ),
            vec!["extra", "left", "right"],
        ),
        (
            edit("merge", &["right", "extra"], vec![target("both", "beta")]),
            vec!["left", "both"],
        ),
        (edit("retire", &["both"], vec![]), vec!["left"]),
        (edit("retire", &["left"], vec![]), vec![]),
        (
            edit("add", &[], vec![target("final", "beta")]),
            vec!["final"],
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let brief = offer(&mut row, &p, t, revision, vec![]);
        assert!(brief.contains("evolution.coverage"));
        let mut d = Decisions::default();
        let view = vote(&row, &mut d, StrategyAction::Approve);
        assert_eq!(view["history"].as_array().unwrap().len(), n);
        assert_eq!(view["revision"]["will_apply"], true);
        assert_eq!(
            view["strategy"]["evolution"]["coverage"]["beta"]["current"],
            2
        );
        t += 240;
        let prompt = survey(&mut row, &p, t, &d);
        assert_eq!(sealed(&row, &p), "applied");
        let view = preview(&row, &mut d);
        assert_eq!(view["strategy"]["evolution"]["remaining"], 7 - n);
        let ids: Vec<_> = view["strategy"]["milestones"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, expected);
        if ids.is_empty() {
            assert_eq!(view["strategy"]["action"], "hold");
        }
        for id in ids {
            assert!(prompt.contains(&format!("Verify the {id} requirement.")));
        }
        if n > 0 {
            assert!(!prompt.contains("Verify the base requirement."));
        }
    }
    // Outlive the rolling window. Retired IDs and objectives remain reserved.
    for _ in 0..12 {
        report(&mut row, &p, t);
        t += 240;
        survey(&mut row, &p, t, &Default::default());
    }
    offer(&mut row, &p, t, addition(), vec![]);
    let view = preview(&row, &mut Default::default());
    assert_eq!(view["revision"]["status"], "dismissed");
    assert_eq!(view["history"].as_array().unwrap().len(), 6);
    assert_eq!(view["strategy"]["milestones"][0]["id"], "final");
    assert_eq!(
        show(&row, &p)["team"]["policy"]["strategy"]["milestones"][0]["id"],
        "base"
    );
    for pointer in [
        "/team/archive/revisions/0/proposal/to/0/objective",
        "/team/archive/revisions/0/proof/domains/0",
        "/team/archive/revisions/5/reference",
        "/team/archive/cycles/0/evolution/fingerprint",
    ] {
        let mut bad = json!(&row);
        *bad.pointer_mut(pointer).unwrap() = json!("altered");
        assert!(
            Record::parse("schedule:v1:research", &bad.to_string()).is_err(),
            "{pointer}"
        );
    }
    let mut missing = json!(&row);
    missing["team"]["archive"]["revisions"]
        .as_array_mut()
        .unwrap()
        .pop();
    assert!(Record::parse("schedule:v1:research", &missing.to_string()).is_err());
}

#[test]
fn withdrawn_rejected_and_stale_ballots_never_roll_into_a_resubmission() {
    let p = plan_with(42, 1);
    let mut t = start();
    let mut row = first(&p, t);
    let mut d = Decisions::default();
    offer(&mut row, &p, t, addition(), vec![]);
    vote(&row, &mut d, StrategyAction::Approve);
    let old = d.strategy.clone();
    assert_eq!(
        vote(&row, &mut d, StrategyAction::Clear)["revision"]["will_apply"],
        false
    );
    for status in ["expired", "rejected", "expired", "applied"] {
        t += 240;
        survey(&mut row, &p, t, &d);
        assert_eq!(sealed(&row, &p), status);
        offer(&mut row, &p, t, addition(), vec![]);
        assert!(
            row.strategy_review(
                &mut d,
                Some((old.keys().next().unwrap(), StrategyAction::Approve))
            )
            .is_err()
        );
        match status {
            "expired" if d.strategy.is_empty() => {
                vote(&row, &mut d, StrategyAction::Reject);
            }
            "rejected" => d.strategy = old.clone(),
            "expired" => {
                vote(&row, &mut d, StrategyAction::Approve);
            }
            _ => {}
        }
    }
    t += 240;
    survey(&mut row, &p, t, &Default::default());
    offer(&mut row, &p, t, edit("retire", &["base"], vec![]), vec![]);
    let view = preview(&row, &mut d);
    assert_eq!(view["strategy"]["evolution"]["remaining"], 0);
    assert_eq!(view["revision"]["status"], "dismissed");
    assert!(view["revision"]["reference"].is_null());
}

#[test]
fn late_first_claim_and_intervening_feedback_each_invalidate_prior_approval() {
    let p = plan_with(30, 4);
    let t = start();
    for rating in [Some(Rating::Irrelevant), Some(Rating::Disputed), None] {
        let mut row = first(&p, t);
        offer(&mut row, &p, t, addition(), vec![]);
        let mut d = Decisions::default();
        vote(&row, &mut d, StrategyAction::Approve);
        if let Some(rating) = rating {
            let view = row.learning_feedback(&mut d.ratings, None).unwrap();
            let r = view["findings"][0]["reference"].as_str().unwrap();
            row.learning_feedback(&mut d.ratings, Some((r, rating)))
                .unwrap();
            let check = preview(&row, &mut d);
            assert_eq!(check["revision"]["status"], "blocked");
            assert_eq!(check["revision"]["will_apply"], false);
            assert_eq!(check["revision"]["blocked_by"], "feedback");
        }
        let time = if rating.is_some() { t + 240 } else { t + 86401 };
        row.allocate_team(&p, at(time), &d, &[]).unwrap();
        let row = restored(&row);
        assert_eq!(sealed(&row, &p), "blocked");
        assert!(
            preview(&row, &mut d)["history"]
                .as_array()
                .unwrap()
                .is_empty()
        );
    }
}

#[test]
fn replacing_a_milestone_cancels_conflicting_approvals_and_auto_start_in_preview_and_dispatch() {
    let p = plan_with(42, 3);
    let t = start();
    for explicit in [true, false] {
        let mut row = first(&p, t);
        let revision = edit(
            "split",
            &["base"],
            vec![target("left", "alpha"), target("right", "beta")],
        );
        offer(&mut row, &p, t, revision, vec![issue()]);
        let mut d = Decisions::default();
        let agenda = row.agenda_review(&mut d.agenda, None, &d.ratings).unwrap();
        let item = &agenda["items"][0];
        assert_eq!(item["will_start"], true);
        if explicit {
            let reference = item["reference"].as_str().unwrap();
            row.agenda_review(
                &mut d.agenda,
                Some((reference, AgendaAction::Approve)),
                &d.ratings,
            )
            .unwrap();
        }
        let approval = vote(&row, &mut d, StrategyAction::Approve);
        assert_eq!(approval["revision"]["supersedes"], json!([item["id"]]));
        let projected = row.agenda_review_with(&mut d, None).unwrap();
        assert_eq!(projected["items"][0]["status"], "superseded");
        assert!(projected["items"][0]["will_start"].is_null());
        assert_eq!(projected["strategy"]["milestones"][0]["id"], "left");
        let prompt = survey(&mut row, &p, t + 240, &d);
        assert!(!prompt.contains("Verify the base requirement."));
        assert_eq!(pending(&row), Work::Synthesize);
        report(&mut row, &p, t + 240);
        let actual = row.agenda_review(&mut d.agenda, None, &d.ratings).unwrap();
        assert_eq!(actual["items"][0]["status"], "superseded");
        assert_eq!(actual["strategy"]["spent"], 0);
    }
}

#[test]
fn retirement_keeps_probe_charges_and_verified_answers_at_their_original_milestone() {
    let p = plan_with(42, 3);
    let t = start();
    for verified in [true, false] {
        let mut row = first(&p, t);
        run(
            &mut row,
            &p,
            t,
            json!({"report":"Requirements","agenda":[issue()]}),
        );
        for _ in 0..2 {
            run(&mut row, &p, t + 240, observe(vec![]));
        }
        let candidate = if verified {
            vec![item("answer", "Version 12 is required", "normal")]
        } else {
            vec![]
        };
        let prompt = run(&mut row, &p, t + 240, json!({"findings":candidate}));
        assert!(prompt.contains("Verify the base requirement."));
        if verified {
            run(&mut row, &p, t + 240, json!({"findings":candidate}));
        }
        // A revision always requires evidence from this cycle's surveys.
        report(&mut row, &p, t + 240);
        let mut d = Decisions::default();
        if !verified {
            let item = row.agenda_review(&mut d.agenda, None, &d.ratings).unwrap();
            let r = item["items"][0]["reference"].as_str().unwrap();
            row.agenda_review(&mut d.agenda, Some((r, AgendaAction::Stop)), &d.ratings)
                .unwrap();
        }
        survey(&mut row, &p, t + 480, &d);
        offer(
            &mut row,
            &p,
            t + 480,
            edit(
                "split",
                &["base"],
                vec![target("one", "alpha"), target("two", "beta")],
            ),
            vec![],
        );
        vote(&row, &mut d, StrategyAction::Approve);
        survey(&mut row, &p, t + 720, &d);
        report(&mut row, &p, t + 720);
        let review = row.agenda_review(&mut d.agenda, None, &d.ratings).unwrap();
        assert_eq!(
            review["items"][0]["status"],
            if verified { "resolved" } else { "stopped" }
        );
        assert_eq!(review["strategy"]["spent"], 1);
        assert_eq!(review["strategy"]["remaining"], 3);
        assert_eq!(review["strategy"]["satisfied"], 0);
        for m in review["strategy"]["milestones"].as_array().unwrap() {
            assert_eq!(m["probes"], 0);
            assert!(m["last_answer"].is_null());
        }
    }
}

#[test]
fn introductions_need_both_an_intake_cycle_and_room_for_a_verified_probe() {
    let t = start();
    for (runs, status) in [(10, "blocked"), (11, "proposed")] {
        let p = plan_with(runs, 2);
        let mut row = first(&p, t);
        offer(&mut row, &p, t, addition(), vec![]);
        let mut d = Decisions::default();
        let check = preview(&row, &mut d);
        assert_eq!(check["revision"]["status"], status);
        if runs == 10 {
            assert_eq!(check["revision"]["blocked_by"], "budget");
        }
        let r = check["revision"]["reference"].as_str().unwrap();
        assert_eq!(
            row.strategy_review(&mut d, Some((r, StrategyAction::Approve)))
                .is_ok(),
            runs == 11
        );
    }
}

#[test]
fn out_of_scope_unseen_or_recycled_targets_and_missing_evidence_are_dismissed() {
    let p = plan_with(42, 3);
    let t = start();
    let mut duplicate = addition();
    duplicate["to"][0]["objective"] = json!("Verify  the base requirement.");
    let mut unsupported = addition();
    unsupported["keys"] = json!(["a", "absent"]);
    for revision in [
        duplicate,
        unsupported,
        edit("retire", &["absent"], vec![]),
        edit("add", &[], vec![target("base", "beta")]),
        edit("add", &[], vec![target("unregistered", "gamma")]),
    ] {
        let mut row = first(&p, t);
        offer(&mut row, &p, t, revision, vec![]);
        let view = preview(&row, &mut Default::default());
        assert_eq!(view["revision"]["status"], "dismissed");
        assert!(view["revision"]["reference"].is_null());
        survey(&mut row, &p, t + 240, &Default::default());
        assert_eq!(sealed(&row, &p), "dismissed");
    }
}

#[test]
fn roster_merge_is_projected_before_revision_eligibility_and_sealed_in_the_same_claim() {
    use crate::schedules::signals::Vote;
    let mut p = plan_with(42, 3);
    let team = p.team.as_mut().unwrap();
    team.governance = Some(Default::default());
    team.scouts.push(Scout {
        domain: "gamma".into(),
        role: "explore".into(),
    });
    team.patrol.as_mut().unwrap().runs_per_cycle = 6;
    p.validate().unwrap();
    let t = start();
    for (removed, expected, domains) in [
        ("beta", "blocked", json!(["alpha", "gamma"])),
        ("gamma", "applied", json!(["alpha", "beta"])),
    ] {
        let mut row = first(&p, t);
        run(&mut row, &p, t, facts());
        run(
            &mut row,
            &p,
            t,
            json!({"report":"Overlap","revision":addition(),
            "proposals":[{"action":"merge","domain":removed,"into":"alpha","key":"a","rationale":"Overlapping surveys"}]}),
        );
        let mut d = Decisions::default();
        vote(&row, &mut d, StrategyAction::Approve);
        let roster = row
            .governance_review_at(&mut d.roster, None, at(t))
            .unwrap();
        let id = roster["proposals"][0]["id"].as_str().unwrap();
        row.governance_review_at(&mut d.roster, Some((Vote::Approve, id)), at(t))
            .unwrap();
        let view = preview(&row, &mut d);
        assert_eq!(view["strategy"]["evolution"]["domains"], domains);
        assert_eq!(view["revision"]["will_apply"], expected == "applied");
        survey(&mut row, &p, t + 240, &d);
        assert_eq!(sealed(&row, &p), expected);
        report(&mut row, &p, t + 240);
        survey(&mut row, &p, t + 480, &Default::default());
        assert_eq!(
            preview(&row, &mut d)["strategy"]["evolution"]["domains"],
            domains
        );
    }
}

#[test]
fn a_final_report_cannot_open_a_vote_and_a_rejected_outcome_cannot_be_rewritten() {
    let t = start();
    let p = plan_with(5, 1);
    let mut row = first(&p, t);
    offer(&mut row, &p, t, addition(), vec![]);
    let mut d = Decisions::default();
    let final_view = preview(&row, &mut d);
    assert_eq!(final_view["open"], false);
    assert_eq!(final_view["revision"]["status"], "expired");
    assert!(final_view["revision"]["reference"].is_null());

    let p = plan_with(15, 1);
    let mut row = first(&p, t);
    offer(&mut row, &p, t, addition(), vec![]);
    vote(&row, &mut d, StrategyAction::Reject);
    survey(&mut row, &p, t + 240, &d);
    let mut bad = json!(&row);
    bad["team"]["archive"]["cycles"][0]["evolution"]["offer"]["status"] = json!("expired");
    assert!(Record::parse("schedule:v1:research", &bad.to_string()).is_err());
}
