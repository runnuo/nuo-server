use super::{
    patrol::{at, observe, report, run},
    planning::adaptive,
    *,
};
use nuo_persistence::config::Governance;

fn governed() -> Schedule {
    let mut p = adaptive(12);
    p.team.as_mut().unwrap().governance = Some(Governance {
        candidates: vec![Scout {
            domain: "ecosystem".into(),
            role: "explore".into(),
        }],
        auto_add: vec!["ecosystem".into()],
    });
    p.validate().unwrap();
    p
}

fn evidence() -> Value {
    item("key", "Crate maintainers need a migration", "normal")
}

fn propose(row: &mut Record, p: &Schedule, time: i64, expected: &str) {
    assert_eq!(pending(row), Work::Synthesize);
    let prompt = run(
        row,
        p,
        time,
        json!({
            "report":"Check the ecosystem impact.",
            "proposals":[{
                "action":"add", "domain":"ecosystem", "key":"key",
                "rationale":"Track the migration for crate maintainers."
            }]
        }),
    );
    assert!(prompt.contains("Crate maintainers need a migration"));
    let review = row
        .governance_review_at(&mut Default::default(), None, at(time))
        .unwrap();
    assert_eq!(review["proposals"][0]["status"], expected);
}

#[test]
fn matching_summaries_with_different_sources_require_owner_approval() {
    let p = governed();
    let mut row = Record::new(&p, now());
    let mut other = evidence();
    other["url"] = json!("https://example.org/other");
    run(&mut row, &p, 0, observe(vec![evidence()]));
    run(&mut row, &p, 0, observe(vec![other]));
    propose(&mut row, &p, 0, "pending");
    let view = show(&row, &p);
    assert_eq!(view["team"]["board"]["key"]["status"], "corroborated");
    assert!(view["team"]["planning"].get("auto_support").is_none());
}

#[test]
fn historical_support_cannot_complete_a_current_single_domain_proposal() {
    let p = governed();
    let mut row = Record::new(&p, now());
    run(&mut row, &p, 0, observe(vec![evidence()]));
    run(&mut row, &p, 0, observe(vec![]));
    report(&mut row, &p, 0);
    assert_eq!(row.next_due, Some(at(120)));

    run(&mut row, &p, 120, observe(vec![]));
    run(&mut row, &p, 120, observe(vec![evidence()]));
    propose(&mut row, &p, 120, "pending");
    let view = show(&row, &p);
    assert_eq!(
        view["team"]["knowledge"]["key"]["domains"],
        json!(["alpha", "beta"])
    );
    assert_eq!(view["team"]["planning"]["single_domain"], json!(["key"]));
}

#[test]
fn failure_of_an_unrelated_review_prevents_automatic_approval_for_the_cycle() {
    let p = governed();
    let mut row = Record::new(&p, now());
    for answer in ["yes", "no"] {
        run(
            &mut row,
            &p,
            0,
            observe(vec![evidence(), item("other", answer, "normal")]),
        );
    }
    assert_eq!(
        pending(&row),
        Work::Verify {
            key: "other".into()
        }
    );
    run(&mut row, &p, 0, json!({"error":"review failed"}));
    propose(&mut row, &p, 0, "pending");
    let view = show(&row, &p);
    let decision = &view["team"]["planning"];
    assert_eq!(decision["reason"], "degraded");
    assert_eq!(decision["failed_checks"], json!(["other"]));
    assert!(decision.get("auto_support").is_none());
}

#[test]
fn replay_requires_two_distinct_supporters_from_the_roster_that_made_the_proposal() {
    let p = governed();
    let mut row = Record::new(&p, now());
    run(&mut row, &p, 0, observe(vec![evidence()]));
    run(&mut row, &p, 0, observe(vec![evidence()]));
    propose(&mut row, &p, 0, "auto_approved");
    run(&mut row, &p, 120, observe(vec![]));
    let path = "/team/archive/cycles/0/planning/auto_support/key";
    let stored = json!(row);
    assert_eq!(stored.pointer(path).unwrap(), &json!(["alpha", "beta"]));
    for forged in [
        json!(["alpha"]),
        json!(["alpha", "alpha"]),
        json!(["alpha", "outsider"]),
        // The new scout has joined this cycle and did not vote last cycle.
        json!(["alpha", "ecosystem"]),
    ] {
        let mut invalid = stored.clone();
        *invalid.pointer_mut(path).unwrap() = forged.clone();
        assert!(
            Record::parse("schedule:v1:research", &invalid.to_string()).is_err(),
            "{forged}"
        );
    }
}

#[test]
fn a_follow_up_echo_cannot_authorize_automatic_admission() {
    let p = governed();
    let mut row = Record::new(&p, now());
    run(
        &mut row,
        &p,
        0,
        json!({"findings":[evidence()],"leads":[{"domain":"beta","key":"key"}]}),
    );
    run(&mut row, &p, 0, observe(vec![]));
    assert!(matches!(pending(&row), Work::Follow { .. }));
    run(&mut row, &p, 0, json!({"findings":[evidence()]}));
    propose(&mut row, &p, 0, "pending");
}

#[test]
fn eligibility_expires_at_dispatch_even_if_the_preview_was_automatic() {
    let p = governed();
    let mut row = Record::new(&p, now());
    for _ in 0..2 {
        run(&mut row, &p, 0, observe(vec![evidence()]));
    }
    propose(&mut row, &p, 0, "auto_approved");
    let view = row
        .governance_review_at(&mut Default::default(), None, at(3600))
        .unwrap();
    assert_eq!(view["proposals"][0]["status"], "pending");
    run(&mut row, &p, 3600, observe(vec![]));
    let team = &show(&row, &p)["team"];
    assert_eq!(team["governance"]["revision"], 0);
    assert_eq!(
        team["cycles"][0]["governance"]["proposals"][0]["status"],
        "expired"
    );
}

#[test]
fn unsupported_nominations_cannot_borrow_evidence_or_authorize_auto_add() {
    for misplaced_first in [false, true] {
        let p = governed();
        let mut row = Record::new(&p, now());
        let invalid = json!({
            "findings":[evidence()],
            "leads":[{"key":"outside","domain":"beta"}]
        });
        let other = observe(vec![
            evidence(),
            item("outside", "another assignment", "normal"),
        ]);
        let mut surveys = [other, invalid];
        if misplaced_first {
            surveys.reverse();
        }
        for s in surveys {
            run(&mut row, &p, 0, s);
        }
        assert_eq!(pending(&row), Work::Synthesize);
        propose(&mut row, &p, 0, "pending");
        let domain = if misplaced_first { "alpha" } else { "beta" };
        let team = &show(&row, &p)["team"];
        assert_eq!(team["dismissed_leads"], json!({(domain):1}));
        assert_eq!(team["sources"]["key"]["supporting_domains"], 2);
        assert_eq!(team["board"]["outside"]["nominations"], json!({}));
        assert_eq!(team["planning"]["quality"][domain]["failed"], 0);
        assert_eq!(team["planning"]["deferred_leads"], json!([]));
    }
}
