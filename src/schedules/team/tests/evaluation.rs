use super::{
    evolution::{addition, first, offer, plan_with, preview, start, survey, vote},
    patrol::{at, observe, report, run},
    *,
};
use crate::schedules::signals::{Rating, StrategyAction};

const PROBE: Usage = Usage {
    requests: 2,
    tokens: 13,
    cost_nano_usd: 17,
    incomplete: false,
};
const REVIEW: Usage = Usage {
    requests: 3,
    tokens: 23,
    cost_nano_usd: 29,
    incomplete: false,
};

// Serialize on both sides of each measured claim. Regular surveys and
// reports carry their own usage and must stay outside the probe totals.
fn measured(
    row: &mut Record,
    p: &Schedule,
    t: i64,
    decisions: &Decisions,
    reply: Value,
    usage: Usage,
) -> String {
    let (index, dispatch) = row.allocate_team(p, at(t), decisions, &[]).unwrap();
    assert!(dispatch.meter.is_some());
    *row = restored(row);
    row.finish_team(
        index,
        at(t),
        Outcome::Succeeded,
        reply.to_string(),
        Some(usage),
    )
    .unwrap();
    *row = restored(row);
    dispatch.prompt
}

// An old conclusion and one new observation support a question. The two
// surveys corroborate the new source, so the host can activate it.
fn propose(
    row: &mut Record,
    p: &Schedule,
    t: i64,
    decisions: &Decisions,
    milestone: &str,
    key: &str,
) {
    let mut fresh = item(key, &format!("New {milestone} dependency"), "normal");
    fresh["url"] = json!(format!("https://build.example.org/{key}"));
    measured(
        row,
        p,
        t,
        decisions,
        observe(vec![item("a", "Compiler change", "normal"), fresh.clone()]),
        Usage {
            requests: 1,
            tokens: 8,
            cost_nano_usd: 2,
            incomplete: false,
        },
    );
    run(row, p, t, observe(vec![fresh]));
    run(
        row,
        p,
        t,
        json!({
            "report":"Dependencies need a version check.",
            "agenda":[{"question":format!("Which {milestone} version is required?"),
                "keys":["a",key],"milestone":milestone}]
        }),
    );
    let list = row
        .agenda_review(&mut Default::default(), None, &Default::default())
        .unwrap();
    assert!(
        list["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["milestone"] == milestone && i["will_start"] == true)
    );
}

fn ready(p: &Schedule, t: i64) -> Record {
    let mut row = first(p, t);
    offer(&mut row, p, t, addition(), vec![]);
    let mut d = Decisions::default();
    assert_eq!(
        vote(&row, &mut d, StrategyAction::Approve)["revision"]["will_apply"],
        true
    );
    propose(&mut row, p, t + 240, &d, "extra", "c");
    survey(&mut row, p, t + 480, &Default::default());
    assert!(matches!(pending(&row), Work::Explore { domain, issue:Some(_), .. } if domain=="beta"));
    assert_eq!(row.attempts, 8);
    row
}

fn result() -> Value {
    json!({"findings":[item("extra-result","Extra requires version 3","normal")]})
}

// The single applied change added one target. Its evaluation should agree
// with the summary even when the original target also has paid probes.
fn evaluation(view: &Value) -> &Value {
    let revision = &view["history"][0];
    let target = &revision["targets"][0];
    assert_eq!(target["id"], "extra");
    assert!(target["retired_after"].is_null());
    let metrics = &revision["evaluation"];
    assert_eq!(metrics["targets"], 1);
    assert_eq!(metrics["probes"], target["probes"]);
    assert_eq!(metrics["verified"], target["verified"]);
    assert_eq!(metrics, &view["strategy"]["evolution"]["summary"]);
    metrics
}

fn assert_charged_once(view: &Value, standing: &str) {
    let metrics = evaluation(view);
    assert_eq!(view["history"][0]["targets"][0]["standing"], standing);
    let verified = u32::from(standing != "unconfirmed");
    let satisfied = u32::from(matches!(standing, "verified" | "useful"));
    assert_eq!(metrics["satisfied"], satisfied);
    assert_eq!(
        metrics["completion_rate"].as_f64(),
        Some(f64::from(satisfied))
    );
    assert_eq!(metrics["useful"], u32::from(standing == "useful"));
    assert_eq!(metrics["probes"], 1);
    assert_eq!(metrics["verified"], verified);
    assert_eq!(metrics["lost_credit"], verified - satisfied);
    assert_eq!(metrics["attempts"], 2);
    assert_eq!(metrics["pending"], 0);
    assert_eq!(
        metrics["usage"],
        json!({
            "requests":5, "tokens":36, "cost_nano_usd":46, "incomplete":false
        })
    );
}

fn verified(p: &Schedule, t: i64) -> Record {
    let mut row = ready(p, t);
    let dispatch = measured(&mut row, p, t + 480, &Default::default(), result(), PROBE);
    assert!(dispatch.contains("Verify the extra requirement."));
    assert!(matches!(pending(&row), Work::VerifyDiscovery { key } if key=="extra-result"));
    let check = measured(&mut row, p, t + 481, &Default::default(), result(), REVIEW);
    assert!(check.contains("Verify the extra requirement."));
    report(&mut row, p, t + 482);
    assert_eq!(row.attempts, 11);
    row
}

fn feedback(row: &Record, rating: Rating) -> Decisions {
    let mut d = Decisions::default();
    let findings = row.learning_feedback(&mut d.ratings, None).unwrap();
    let reference = findings["findings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["key"] == "extra-result")
        .unwrap()["reference"]
        .as_str()
        .unwrap();
    row.learning_feedback(&mut d.ratings, Some((reference, rating)))
        .unwrap();
    d
}

#[test]
fn only_closed_cycles_contribute_attempts_and_usage_even_when_verification_finds_nothing() {
    let p = plan_with(60, 4);
    let t = start();
    let mut row = ready(&p, t);
    let before = preview(&row, &mut Default::default());
    assert_eq!(before["history"][0]["targets"][0]["standing"], "no_answer");
    assert_eq!(evaluation(&before)["pending"], 0);
    for (reply, usage) in [(result(), PROBE), (json!({"findings":[]}), REVIEW)] {
        let (index, _) = row.claim_team(&p, at(t + 480)).unwrap();
        row = restored(&row);
        let view = preview(&row, &mut Default::default());
        assert_eq!(view["strategy"]["spent"], 1);
        let pending = evaluation(&view);
        assert_eq!(pending["pending"], 1);
        assert_eq!(pending["probes"], 0);
        assert_eq!(pending["attempts"], 0);
        assert_eq!(pending["usage"], json!(Usage::default()));
        row.finish_team(
            index,
            at(t + 480),
            Outcome::Succeeded,
            reply.to_string(),
            Some(usage),
        )
        .unwrap();
        row = restored(&row);
    }
    let before_report = preview(&row, &mut Default::default());
    assert_eq!(evaluation(&before_report)["probes"], 0);
    report(&mut row, &p, t + 480);
    let closed = preview(&row, &mut Default::default());
    assert_charged_once(&closed, "unconfirmed");
}

#[test]
fn an_added_milestone_earns_only_its_own_probe_and_independent_review() {
    let p = plan_with(60, 4);
    let t = start();
    let mut row = verified(&p, t);
    let view = preview(&row, &mut Default::default());
    assert_eq!(view["strategy"]["spent"], 1);
    assert_eq!(view["strategy"]["satisfied"], 1);
    assert_eq!(view["history"].as_array().unwrap().len(), 1);
    assert_charged_once(&view, "verified");
    let team = &show(&row, &p)["team"];
    assert_eq!(team["cycle_usage"]["cost_nano_usd"], 50);
    assert_eq!(
        team["knowledge"]["extra-result"]["current"],
        result()["findings"][0]
    );

    propose(&mut row, &p, t + 730, &Default::default(), "base", "d");
    survey(&mut row, &p, t + 980, &Default::default());
    assert!(
        matches!(pending(&row), Work::Explore { domain, issue:Some(_), .. } if domain=="alpha")
    );
    let base = json!({"findings":[item("base-result","Base requires version 1","normal")]});
    run(&mut row, &p, t + 980, base.clone());
    run(&mut row, &p, t + 980, base);
    report(&mut row, &p, t + 980);
    let both = preview(&row, &mut Default::default());
    assert_eq!(both["strategy"]["spent"], 2);
    assert_eq!(both["strategy"]["satisfied"], 2);
    assert_charged_once(&both, "verified");
    assert_eq!(evaluation(&view), evaluation(&both));

    // Attribution survives the short patrol window that held both receipts.
    for n in 1..=11 {
        let later = t + 980 + 240 * n;
        survey(&mut row, &p, later, &Default::default());
        report(&mut row, &p, later);
    }
    let recent = show(&row, &p);
    assert!(
        recent["team"]["cycles"]
            .as_array()
            .unwrap()
            .iter()
            .all(|c| c["exploration"].is_null())
    );
    assert_charged_once(
        &preview(&restored(&row), &mut Default::default()),
        "verified",
    );
}

#[test]
fn feedback_and_a_later_correction_reassess_the_exact_answer_without_refunding_its_probe() {
    let p = plan_with(60, 4);
    let t = start();
    let mut row = verified(&p, t);
    let mut useful = feedback(&row, Rating::Useful);
    let projected = preview(&row, &mut useful);
    assert_eq!(projected["strategy"]["satisfied"], 1);
    assert_charged_once(&projected, "useful");
    assert_charged_once(&preview(&row, &mut Default::default()), "verified");
    survey(&mut row, &p, t + 730, &useful);
    report(&mut row, &p, t + 730);
    assert_charged_once(&preview(&row, &mut Default::default()), "useful");
    let irrelevant = preview(&row, &mut feedback(&row, Rating::Irrelevant));
    assert_charged_once(&irrelevant, "irrelevant");
    let mut disputed = feedback(&row, Rating::Disputed);
    let challenged = preview(&row, &mut disputed);
    assert_eq!(challenged["strategy"]["satisfied"], 0);
    assert_charged_once(&challenged, "disputed");
    assert_eq!(show(&row, &p)["team"]["strategy"]["satisfied"], 1);
    survey(&mut row, &p, t + 980, &disputed);
    assert_eq!(
        pending(&row),
        Work::Verify {
            key: "extra-result".into()
        }
    );
    let corrected = item(
        "extra-result",
        "Extra actually requires version 4",
        "normal",
    );
    run(&mut row, &p, t + 980, json!({"findings":[corrected]}));
    report(&mut row, &p, t + 980);
    let team = &show(&row, &p)["team"];
    assert_eq!(team["knowledge"]["extra-result"]["current"], corrected);
    assert_eq!(
        team["knowledge"]["extra-result"]["previous"],
        result()["findings"][0]
    );
    assert_eq!(team["strategy"]["satisfied"], 0);
    assert_eq!(team["strategy"]["spent"], 1);
    assert_charged_once(&preview(&row, &mut Default::default()), "replaced");
}

#[test]
fn replacing_and_retiring_targets_freezes_only_the_original_result_and_preserves_verdicts() {
    use super::evolution::{edit, target};
    use crate::schedules::signals::Verdict;
    let p = plan_with(90, 6);
    let t = start();
    let mut row = verified(&p, t);
    survey(&mut row, &p, t + 730, &Default::default());
    let split = edit(
        "split",
        &["extra"],
        vec![target("one", "alpha"), target("two", "beta")],
    );
    offer(&mut row, &p, t + 730, split, vec![]);
    let mut d = feedback(&row, Rating::Useful);
    let before = vote(&row, &mut d, StrategyAction::Approve);
    let initial_ref = before["history"][0]["reference"].as_str().unwrap();
    let next_ref = before["revision"]["reference"].as_str().unwrap();
    assert!(
        row.rate_revision(&mut d.verdicts, next_ref, Some(Verdict::Helpful))
            .is_err()
    );
    row.rate_revision(&mut d.verdicts, initial_ref, Some(Verdict::Helpful))
        .unwrap();
    let rated = preview(&row, &mut d);
    assert_eq!(rated["revision"], before["revision"]);
    assert_eq!(rated["history"][0]["verdict"], "helpful");
    survey(&mut row, &p, t + 980, &d);
    let merge = edit("merge", &["one", "two"], vec![target("combined", "beta")]);
    let prompt = offer(&mut row, &p, t + 980, merge, vec![]);
    assert!(prompt.contains("lost_credit") && prompt.contains("helpful"));
    let current = preview(&row, &mut d);
    let target = &current["history"][0]["targets"][0];
    assert_eq!(target["standing"], "useful");
    assert_eq!(target["first_verified_cycle"], 3);
    assert_eq!(target["retired_after"], 4);
    assert_eq!(current["history"][1]["removed"][0], *target);
    assert_eq!(current["history"][1]["evaluation"]["untried"], 2);
    assert_eq!(current["history"][1]["evaluation"]["probes"], 0);
    let summary = &current["strategy"]["evolution"]["summary"];
    assert_eq!(summary["targets"], 3);
    assert_eq!(summary["probes"], 1);
    assert_eq!(summary["completion_rate"], 1.0 / 3.0);
    assert_eq!(current["strategy"]["satisfied"], 0);
    assert_eq!(current["strategy"]["evolution"]["verdicts"]["unrated"], 1);
    assert_eq!(
        current["strategy"]["evolution"]["verdicts"]["mistake_rate"],
        0.0
    );

    // Later feedback on the old discovery cannot rewrite a retirement.
    d.ratings = feedback(&row, Rating::Irrelevant).ratings;
    row.rate_revision(&mut d.verdicts, next_ref, Some(Verdict::Mistake))
        .unwrap();
    vote(&row, &mut d, StrategyAction::Approve);
    survey(&mut row, &p, t + 1230, &d);
    offer(
        &mut row,
        &p,
        t + 1230,
        edit("retire", &["combined"], vec![]),
        vec![],
    );
    vote(&row, &mut d, StrategyAction::Approve);
    survey(&mut row, &p, t + 1480, &d);
    let check = show(&restored(&row), &p);
    let result = &check["team"]["strategy"]["evolution"];
    assert_eq!(
        result["verdicts"],
        json!({"helpful":1,"mistake":1,"unrated":2,"mistake_rate":0.5})
    );
    assert_eq!(result["summary"]["targets"], 4);
    assert_eq!(result["summary"]["completion_rate"], 0.25);
    assert_eq!(result["summary"]["usage"]["cost_nano_usd"], 46);
    let latest = preview(&row, &mut d);
    assert_eq!(latest["history"][0]["targets"][0], *target);
    assert_eq!(latest["history"][3]["evaluation"]["targets"], 0);
    assert!(latest["history"][3]["evaluation"]["completion_rate"].is_null());
    row.rate_revision(&mut d.verdicts, next_ref, None).unwrap();
    assert_eq!(
        preview(&row, &mut d)["strategy"]["evolution"]["verdicts"]["mistake"],
        0
    );
    assert_eq!(
        show(&row, &p)["team"]["strategy"]["evolution"]["verdicts"]["mistake"],
        1
    );

    for (pointer, value) in [
        (
            "/team/archive/cycles/0/evolution/verdicts/0",
            json!("mistake"),
        ),
        ("/team/archive/revisions/1/retired/0", json!("irrelevant")),
        (
            "/team/archive/investments/0/detail/usage/cost_nano_usd",
            json!(45),
        ),
        ("/team/archive/investments/0/detail/attempts", json!(1)),
    ] {
        let mut invalid = json!(&row);
        *invalid.pointer_mut(pointer).unwrap() = value;
        assert!(
            Record::parse("schedule:v1:research", &invalid.to_string()).is_err(),
            "{pointer}"
        );
    }
}

#[test]
fn interrupted_claims_keep_known_spend_but_never_claim_a_complete_price() {
    let p = plan_with(30, 2);
    let t = start();
    for review in [true, false] {
        let mut row = ready(&p, t);
        if review {
            measured(&mut row, &p, t + 480, &Default::default(), result(), PROBE);
        }
        row.claim_team(&p, at(t + 480)).unwrap();
        row.interrupt_all(at(t + 481), "lost").unwrap();
        row = restored(&row);
        row.interrupt_all(at(t + 481), "again").unwrap();
        report(&mut row, &p, t + 482);
        let view = preview(&row, &mut Default::default());
        let m = evaluation(&view);
        assert_eq!(m["usage"]["incomplete"], true);
        assert_eq!(m["usage"]["cost_nano_usd"], if review { 17 } else { 0 });
        assert_eq!(m["attempts"], if review { 2 } else { 1 });
        assert_eq!(m["probes"], 1);
        assert_eq!(m["unanswered"], 1);
        assert_eq!(m[if review { "unconfirmed" } else { "failed" }], 1);
        assert_eq!(m["verified"], 0);
        assert!(
            view["strategy"]["evolution"]["history"][0]["evaluation"]["cost_nano_usd"].is_null()
        );
        survey(&mut row, &p, t + 730, &Default::default());
        assert_eq!(
            show(&restored(&row), &p)["team"]["strategy"]["evolution"]["summary"],
            *m
        );
    }
}

#[test]
fn a_rating_for_a_correction_cannot_be_attributed_to_the_replaced_version() {
    let p = plan_with(42, 3);
    let t = start();
    let mut row = verified(&p, t);
    let corrected = item("extra-result", "Revised answer", "normal");
    run(&mut row, &p, t + 730, observe(vec![corrected.clone()]));
    run(&mut row, &p, t + 730, observe(vec![]));
    run(&mut row, &p, t + 730, json!({"findings":[corrected]}));
    report(&mut row, &p, t + 730);
    for rating in [Rating::Irrelevant, Rating::Useful, Rating::Disputed] {
        let view = preview(&row, &mut feedback(&row, rating));
        assert_charged_once(&view, "replaced");
    }
}

// Re-create the serialized shape of the previous version with an applied
// retirement and the old receipt fingerprints. Reopening it must preserve
// proven work without inventing a historical price or evidence snapshot.
#[test]
fn legacy_changes_remain_readable_without_fabricating_usage_or_completion() {
    use super::evolution::edit;
    use crate::schedules::team::exploration::digest;
    let p = plan_with(90, 6);
    let t = start();
    let mut row = verified(&p, t);
    survey(&mut row, &p, t + 730, &Default::default());
    offer(
        &mut row,
        &p,
        t + 730,
        edit("retire", &["extra"], vec![]),
        vec![],
    );
    let mut d = Decisions::default();
    vote(&row, &mut d, StrategyAction::Approve);
    survey(&mut row, &p, t + 980, &d);
    let mut old = json!(&row);
    let archive = &mut old["team"]["archive"];
    archive["investments"][0]
        .as_object_mut()
        .unwrap()
        .remove("detail")
        .unwrap();
    let charges = archive["investments"].clone();
    let change = &mut archive["revisions"][1];
    change.as_object_mut().unwrap().remove("retired").unwrap();
    let head = digest(&json!([change["reference"], change["applied"]]).to_string());
    for cycle in archive["cycles"].as_array_mut().unwrap() {
        let n = cycle["number"].as_u64().unwrap();
        if n == 4 {
            let audit = &mut cycle["evolution"];
            audit["fingerprint"] = json!(digest(
                &json!(["strategy-review-v1", n, head, audit["offer"]]).to_string()
            ));
        }
        if n >= 3 {
            let review = &mut cycle["agenda"]["strategy"];
            review["fingerprint"] = json!(digest(
                &json!([
                    "strategy-v1",
                    n,
                    review["spent"],
                    review["satisfied"],
                    review["action"],
                    charges
                ])
                .to_string()
            ));
        }
    }
    let mut row = Record::parse("schedule:v1:research", &old.to_string()).unwrap();
    let view = preview(&row, &mut Default::default());
    let m = &view["history"][0]["evaluation"];
    assert_eq!(m["probes"], 1);
    assert_eq!(m["verified"], 1);
    assert_eq!(m["unknown"], 1);
    assert_eq!(m["lost_credit"], 0);
    assert_eq!(m["missing_detail"], 1);
    assert!(m["attempts"].is_null());
    assert_eq!(m["usage"]["incomplete"], true);
    assert!(m["completion_rate"].is_null());
    assert_eq!(view["history"][1]["removed"][0]["standing"], "unknown");
    // New measurements coexist with the unmetered prefix.
    report(&mut row, &p, t + 980);
    propose(&mut row, &p, t + 1230, &Default::default(), "base", "d");
    survey(&mut row, &p, t + 1480, &Default::default());
    run(&mut row, &p, t + 1480, json!({"findings":[]}));
    report(&mut row, &p, t + 1480);
    survey(&mut row, &p, t + 1730, &Default::default());
    let after = preview(&restored(&row), &mut Default::default());
    assert_eq!(after["history"][0]["evaluation"], *m);
    assert_eq!(after["strategy"]["evolution"]["initial"]["attempts"], 1);
    assert_eq!(after["strategy"]["evolution"]["initial"]["empty"], 1);
    assert_eq!(after["strategy"]["spent"], 2);
}
