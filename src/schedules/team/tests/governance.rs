use super::{
    patrol::{at, observe, report, run, run_with_votes},
    planning::adaptive,
    *,
};
use crate::schedules::signals::{Vote, Votes};
use nuo_persistence::config::Governance;

fn scout(domain: &str) -> Scout {
    Scout {
        domain: domain.into(),
        role: "explore".into(),
    }
}

fn plan_with_candidates(total: u32) -> Schedule {
    let mut p = adaptive(total);
    p.team.as_mut().unwrap().governance = Some(Governance {
        candidates: vec![scout("gamma"), scout("delta")],
        auto_add: vec!["gamma".into()],
    });
    p.validate().unwrap();
    p
}

fn shared() -> Value {
    item("shared", "A current issue", "normal")
}

fn add(domain: &str) -> Value {
    json!({"action":"add","domain":domain,"key":"shared","rationale":"Coverage gap"})
}

fn propose(row: &mut Record, p: &Schedule, t: i64, proposals: Value) -> Value {
    assert_eq!(pending(row), Work::Synthesize);
    run(
        row,
        p,
        t,
        json!({"report":"Evidence summary","proposals":proposals}),
    );
    row.governance_review_at(&mut Votes::new(), None, at(t))
        .unwrap()
}

fn id(view: &Value, i: usize) -> &str {
    view["proposals"][i]["id"].as_str().unwrap()
}

fn approve(row: &Record, t: i64, reference: &str) -> Votes {
    let mut votes = Votes::new();
    row.governance_review_at(&mut votes, Some((Vote::Approve, reference)), at(t))
        .unwrap();
    votes
}

#[test]
fn merge_routes_history_only_to_the_target_and_undo_preserves_provenance_and_spend() {
    let p = plan_with_candidates(18);
    let mut row = Record::new(&p, now());
    let original = p.team.as_ref().unwrap();
    run(
        &mut row,
        &p,
        0,
        observe(vec![shared(), item("private", "alpha only", "low")]),
    );
    run(&mut row, &p, 0, observe(vec![shared()]));
    let view = propose(&mut row, &p, 0, json!([add("delta")]));
    assert_eq!(view["proposals"][0]["status"], "pending");
    let votes = approve(&row, 0, id(&view, 0));
    assert_eq!(row.attempts, 3);
    assert_eq!(row.team.as_ref().unwrap().scouts(), original.scouts);
    run_with_votes(&mut row, &p, 240, observe(vec![shared()]), &votes);
    assert!(
        row.governance_review_at(
            &mut Votes::new(),
            Some((Vote::Revoke, id(&view, 0))),
            at(240)
        )
        .is_err()
    );
    let stored = json!(&row);
    for (path, value) in [
        ("/team/archive/cycles/0/governance/votes", json!({})),
        (
            "/team/archive/cycles/0/governance/proposals/0/status",
            json!("expired"),
        ),
        (
            "/team/archive/organization/roster/active/2/role",
            json!("skill"),
        ),
        ("/team/archive/organization/revision", json!(9)),
        ("/team/archive/cycles/0/governance/at", json!(at(241))),
    ] {
        let mut altered = stored.clone();
        *altered.pointer_mut(path).unwrap() = value;
        assert!(
            Record::parse("schedule:v1:research", &altered.to_string()).is_err(),
            "{path}"
        );
    }
    let beta = run(&mut row, &p, 240, observe(vec![shared()]));
    let delta = run(&mut row, &p, 240, observe(vec![]));
    assert!(!beta.contains("alpha only") && !delta.contains("alpha only"));
    let view = propose(
        &mut row,
        &p,
        240,
        json!([{"action":"merge","domain":"alpha","into":"beta","key":"shared","rationale":"Overlapping coverage"}]),
    );
    let merge = id(&view, 0);
    let votes = approve(&row, 240, merge);
    let beta = run_with_votes(&mut row, &p, 480, observe(vec![]), &votes);
    let delta = run(&mut row, &p, 480, observe(vec![]));
    assert!(beta.contains("alpha only") && beta.contains("UNTRUSTED"));
    assert!(!delta.contains("alpha only"));
    report(&mut row, &p, 480);
    let team = &show(&row, &p)["team"];
    assert_eq!(team["governance"]["merged"], json!({"alpha":"beta"}));
    assert_eq!(team["governance"]["reversible"]["id"], merge);
    assert_eq!(team["knowledge"]["private"]["domains"], json!(["alpha"]));
    assert_eq!(
        team["cycles"][1]["governance"]["proposals"][0]["status"],
        "applied"
    );
    let mut votes = Votes::new();
    let view = row
        .governance_review_at(&mut votes, Some((Vote::Revoke, merge)), at(480))
        .unwrap();
    assert_eq!(view["next_roster"].as_array().unwrap().len(), 3);
    assert_eq!(view["active"].as_array().unwrap().len(), 2);
    let alpha = run_with_votes(&mut row, &p, 720, observe(vec![]), &votes);
    let beta = run(&mut row, &p, 720, observe(vec![]));
    assert!(alpha.contains("alpha only") && !beta.contains("alpha only"));
    assert_eq!(row.team.as_ref().unwrap().policy, *original);
    let team = &show(&row, &p)["team"];
    assert_eq!(team["governance"]["revision"], 3);
    assert!(team["governance"]["reversible"].is_null());
    assert_eq!(team["cycles"][0]["governance"]["reverted"], merge);
    assert_eq!(team["usage"]["cost_nano_usd"], 24);
    assert_eq!(row.attempts, 12);
}

#[test]
fn retirement_requires_owner_consent_and_cannot_expand_the_candidate_list() {
    let mut p = plan_with_candidates(17);
    let team = p.team.as_mut().unwrap();
    team.scouts.push(scout("original"));
    team.governance.as_mut().unwrap().candidates.clear();
    team.governance.as_mut().unwrap().auto_add.clear();
    p.validate().unwrap();
    let mut row = Record::new(&p, now());
    for t in [0, 240] {
        for _ in 0..3 {
            run(&mut row, &p, t, observe(vec![]));
        }
        if t == 0 {
            report(&mut row, &p, t);
        }
    }
    let view = propose(
        &mut row,
        &p,
        240,
        json!([{"action":"retire","domain":"original","rationale":"Empty twice"}]),
    );
    assert_eq!(view["proposals"][0]["status"], "pending");
    let votes = approve(&row, 240, id(&view, 0));
    run_with_votes(&mut row, &p, 480, observe(vec![shared()]), &votes);
    run(&mut row, &p, 480, observe(vec![shared()]));
    let next = propose(&mut row, &p, 480, json!([add("original")]));
    assert_eq!(next["proposals"][0]["status"], "blocked");
    assert_eq!(next["active"].as_array().unwrap().len(), 2);
    let mut votes = Votes::new();
    row.governance_review_at(&mut votes, Some((Vote::Revoke, id(&view, 0))), at(480))
        .unwrap();
    run_with_votes(&mut row, &p, 720, observe(vec![]), &votes);
    assert_eq!(row.team.as_ref().unwrap().scouts(), p.team.unwrap().scouts);
}

#[test]
fn veto_outlives_a_cycle_and_one_explicit_approval_wins_without_replaying_stale_votes() {
    let p = plan_with_candidates(19);
    for veto in [Vote::Reject, Vote::Revoke] {
        let mut row = Record::new(&p, now());
        for _ in 0..2 {
            run(&mut row, &p, 0, observe(vec![shared()]));
        }
        let first = propose(
            &mut row,
            &p,
            0,
            json!([add("gamma"), add("delta"), add("outside")]),
        );
        assert_eq!(first["proposals"][0]["status"], "auto_approved");
        assert_eq!(first["proposals"][2]["status"], "blocked");
        let mut votes = Votes::new();
        let cast = row
            .governance_review_at(&mut votes, Some((veto, id(&first, 0))), at(0))
            .unwrap();
        assert_eq!(cast["next_roster"].as_array().unwrap().len(), 2);
        run_with_votes(&mut row, &p, 240, observe(vec![shared()]), &votes);
        run(&mut row, &p, 240, observe(vec![shared()]));
        let next = propose(&mut row, &p, 240, json!([add("gamma"), add("delta")]));
        assert_eq!(next["proposals"][0]["status"], "pending");
        assert_ne!(id(&first, 0), id(&next, 0));
        assert!(
            row.governance_review_at(&mut votes, Some((Vote::Approve, id(&first, 0))), at(240))
                .is_err()
        );
        row.governance_review_at(&mut votes, Some((Vote::Approve, id(&next, 0))), at(240))
            .unwrap();
        assert_eq!(votes.len(), 1);
        assert!(
            row.governance_review_at(&mut votes, Some((Vote::Approve, id(&next, 1))), at(240))
                .is_err()
        );
        run_with_votes(&mut row, &p, 480, observe(vec![]), &votes);
        let team = &show(&row, &p)["team"];
        assert_eq!(team["governance"]["active"][2]["domain"], "gamma");
        assert_eq!(team["governance"]["auto_blocked"], json!([]));
        assert_eq!(
            team["cycles"][0]["governance"]["proposals"][1]["status"],
            "expired"
        );
    }
}

#[test]
fn insufficient_lifetime_attempts_block_even_explicit_additions() {
    let p = plan_with_candidates(6);
    let mut row = Record::new(&p, now());
    for _ in 0..2 {
        run(&mut row, &p, 0, observe(vec![shared()]));
    }
    let view = propose(&mut row, &p, 0, json!([add("gamma")]));
    assert_eq!(view["proposals"][0]["status"], "blocked");
    assert!(
        row.governance_review_at(
            &mut Votes::new(),
            Some((Vote::Approve, id(&view, 0))),
            at(0)
        )
        .is_err()
    );
    for _ in 0..2 {
        run(&mut row, &p, 240, observe(vec![]));
    }
    report(&mut row, &p, 240);
    assert!(row.next_due.is_none());
    assert_eq!(row.attempts, 6);
}

#[test]
fn undo_and_lifetime_counters_survive_ejection_of_the_original_receipt() {
    let p = plan_with_candidates(56);
    let mut row = Record::new(&p, now());
    for _ in 0..2 {
        run(&mut row, &p, 0, observe(vec![shared()]));
    }
    let view = propose(&mut row, &p, 0, json!([add("gamma")]));
    for n in 1..=11 {
        for _ in 0..3 {
            run(&mut row, &p, n * 240, observe(vec![]));
        }
        report(&mut row, &p, n * 240);
    }
    let team = &show(&row, &p)["team"];
    assert_eq!(
        team["governance"]["lifetime_quality"]["alpha"]["surveys"],
        12
    );
    assert_eq!(team["planning"]["quality"]["alpha"]["surveys"], 10);
    let mut invalid = json!(&row);
    invalid["team"]["archive"]["lifetime_quality"]["alpha"]["surveys"] = json!(3);
    assert!(Record::parse("schedule:v1:research", &invalid.to_string()).is_err());
    let mut votes = Votes::new();
    row.governance_review_at(&mut votes, Some((Vote::Revoke, id(&view, 0))), at(2640))
        .unwrap();
    run_with_votes(&mut row, &p, 2880, observe(vec![]), &votes);
    let team = &show(&row, &p)["team"];
    assert_eq!(team["governance"]["active"].as_array().unwrap().len(), 2);
    assert_eq!(
        team["governance"]["lifetime_quality"]["gamma"]["surveys"],
        11
    );
    assert_eq!(team["usage"]["requests"], 48);
}

#[test]
fn explicit_choice_preempts_automatic_selection_and_a_reversal_excludes_other_changes() {
    let p = plan_with_candidates(18);
    let mut row = Record::new(&p, now());
    for _ in 0..2 {
        run(&mut row, &p, 0, observe(vec![shared()]));
    }
    let view = propose(&mut row, &p, 0, json!([add("gamma"), add("delta")]));
    assert_eq!(view["next_roster"][2]["domain"], "gamma");
    let votes = approve(&row, 0, id(&view, 1));
    run_with_votes(&mut row, &p, 240, observe(vec![shared()]), &votes);
    for _ in 0..2 {
        run(&mut row, &p, 240, observe(vec![shared()]));
    }
    let next = propose(
        &mut row,
        &p,
        240,
        json!([{"action":"merge","domain":"delta","into":"beta","key":"shared","rationale":"Overlap"}]),
    );
    assert_eq!(next["active"][2]["domain"], "delta");
    let mut votes = Votes::new();
    row.governance_review_at(&mut votes, Some((Vote::Revoke, id(&view, 1))), at(240))
        .unwrap();
    assert!(
        row.governance_review_at(&mut votes, Some((Vote::Approve, id(&next, 0))), at(240))
            .is_err()
    );
    assert_eq!(votes.len(), 1);
    run_with_votes(&mut row, &p, 480, observe(vec![]), &votes);
    let org = &show(&row, &p)["team"]["governance"];
    assert_eq!(org["active"], json!([scout("alpha"), scout("beta")]));
    assert_eq!(org["merged"], json!({}));
}

#[test]
fn merged_candidate_needs_explicit_readmission_which_ends_inheritance() {
    let p = plan_with_candidates(20);
    let mut row = Record::new(&p, now());
    for _ in 0..2 {
        run(&mut row, &p, 0, observe(vec![shared()]));
    }
    propose(&mut row, &p, 0, json!([add("gamma")]));
    for _ in 0..2 {
        run(&mut row, &p, 240, observe(vec![shared()]));
    }
    run(
        &mut row,
        &p,
        240,
        observe(vec![shared(), item("extra", "gamma only", "normal")]),
    );
    let view = propose(
        &mut row,
        &p,
        240,
        json!([{"action":"merge","domain":"gamma","into":"alpha","key":"shared","rationale":"Overlap"}]),
    );
    let votes = approve(&row, 240, id(&view, 0));
    let alpha = run_with_votes(&mut row, &p, 480, observe(vec![shared()]), &votes);
    assert!(alpha.contains("gamma only"));
    run(&mut row, &p, 480, observe(vec![shared()]));
    let next = propose(&mut row, &p, 480, json!([add("gamma")]));
    assert_eq!(next["proposals"][0]["status"], "pending");
    let votes = approve(&row, 480, id(&next, 0));
    let alpha = run_with_votes(&mut row, &p, 720, observe(vec![]), &votes);
    assert!(!alpha.contains("gamma only"));
    run(&mut row, &p, 720, observe(vec![]));
    let gamma = run(&mut row, &p, 720, observe(vec![]));
    assert!(gamma.contains("gamma only"));
    let org = &show(&row, &p)["team"]["governance"];
    assert_eq!(org["merged"], json!({}));
    assert_eq!(org["auto_blocked"], json!([]));
}
