use super::{
    patrol::{at, observe, report, run},
    planning::adaptive,
    *,
};
use crate::schedules::signals::{Rating, Ratings};
use nuo_persistence::config::{Agenda, Milestone, Strategy};

const UPGRADE: &str = "Determine which upgrade is required.";
const FORMAT: &str = "Identify the revised archive format.";
const FIRST: &str = "Which version is required?";
const SECOND: &str = "How is the archive encoded?";

fn plan_with(cap: u32) -> Schedule {
    let mut p = adaptive(65);
    let team = p.team.as_mut().unwrap();
    team.exploration = Some(Default::default());
    team.agenda = Some(Agenda {
        auto_start: true,
        ..Default::default()
    });
    let patrol = team.patrol.as_mut().unwrap();
    patrol.runs_per_cycle = 5;
    patrol.planning.as_mut().unwrap().learning = true;
    team.strategy = Some(Strategy {
        evolution: None,
        max_probes: cap,
        milestones: vec![
            Milestone {
                id: "upgrade".into(),
                domain: "beta".into(),
                objective: UPGRADE.into(),
                weight: 5,
            },
            Milestone {
                id: "format".into(),
                domain: "alpha".into(),
                objective: FORMAT.into(),
                weight: 1,
            },
        ],
    });
    p.validate().unwrap();
    p
}

fn start() -> i64 {
    Timestamp::now().as_second() - now().as_second() - 2000
}

fn ask(question: &str, keys: [&str; 2], milestone: &str) -> Value {
    json!({"question":question,"keys":keys,"milestone":milestone})
}

fn facts() -> Vec<Value> {
    ["a", "b", "c"]
        .into_iter()
        .map(|k| {
            let mut f = item(k, &format!("Change {k}"), "normal");
            f["url"] = json!(format!("https://{k}.example.org/release"));
            f
        })
        .collect()
}

fn survey(row: &mut Record, p: &Schedule, t: i64) {
    for _ in 0..2 {
        run(row, p, t, observe(vec![]));
    }
}

fn propose(p: &Schedule, t: i64, questions: Vec<Value>) -> Record {
    let mut row = Record::new(p, now());
    for _ in 0..2 {
        run(&mut row, p, t, observe(facts()));
    }
    run(
        &mut row,
        p,
        t,
        json!({"report":"Evidence","agenda":questions}),
    );
    row
}

fn two(p: &Schedule, t: i64) -> Record {
    propose(
        p,
        t,
        vec![
            ask(SECOND, ["b", "c"], "format"),
            ask(FIRST, ["a", "b"], "upgrade"),
        ],
    )
}

fn review(row: &Record) -> Value {
    row.agenda_review(&mut Default::default(), None, &Default::default())
        .unwrap()
}

fn answer(row: &mut Record, p: &Schedule, t: i64) {
    let candidate = json!({"findings":[item("upgrade-result","Version 12 is required","normal")]});
    let task = run(row, p, t, candidate.clone());
    assert!(task.contains(UPGRADE) && !task.contains(FORMAT));
    assert!(task.contains("domain \"beta\""));
    let check = run(row, p, t, candidate);
    assert!(check.contains(UPGRADE) && check.contains("Version 12 is required"));
    assert!(!check.contains("Change a") && !check.contains(FORMAT));
}

#[test]
fn portfolio_selects_by_weight_then_pivots_and_never_overspends_the_shared_cap() {
    let p = plan_with(2);
    let t = start();
    let mut row = two(&p, t);
    let initial = review(&row);
    assert_eq!(initial["strategy"]["action"], "review");
    assert_eq!(initial["strategy"]["spent"], 0);
    survey(&mut row, &p, t + 240);
    assert_eq!(review(&row)["strategy"]["focus"], "upgrade");
    let (index, dispatch) = row.claim_team(&p, at(t + 240)).unwrap();
    assert!(dispatch.prompt.contains(UPGRADE) && dispatch.prompt.contains(FIRST));
    assert!(dispatch.prompt.contains("domain \"beta\""));
    row = restored(&row);
    let pending = review(&row);
    assert_eq!(pending["strategy"]["spent"], 1);
    assert_eq!(
        pending["strategy"]["milestones"][0]["status"],
        "investigating"
    );
    row.finish_team(
        index,
        at(t + 240),
        Outcome::Succeeded,
        json!({"findings":[]}).to_string(),
        Some(Usage::default()),
    )
    .unwrap();
    report(&mut row, &p, t + 240);
    let pivot = review(&row);
    assert_eq!(pivot["strategy"]["action"], "pivot");
    assert_eq!(pivot["strategy"]["focus"], "format");
    assert_eq!(pivot["strategy"]["milestones"][0]["gap"], "unconfirmed");
    assert_eq!(
        show(&row, &p)["team"]["cycles"][0]["agenda"]["strategy"]["action"],
        "pivot"
    );
    survey(&mut row, &p, t + 480);
    let probe = run(
        &mut row,
        &p,
        t + 480,
        json!({"findings":[item("unconfirmed","Candidate","normal")]}),
    );
    assert!(probe.contains(SECOND) && probe.contains(FORMAT) && !probe.contains(UPGRADE));
    let check = run(&mut row, &p, t + 480, json!({"findings":[]}));
    assert!(check.contains(FORMAT));
    report(&mut row, &p, t + 480);
    let stopped = review(&row);
    assert_eq!(stopped["strategy"]["action"], "stop");
    assert_eq!(stopped["strategy"]["remaining"], 0);
    assert_eq!(stopped["strategy"]["spent"], 2);
    assert!(
        stopped["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|i| i["status"] == "budget_spent" && i.get("reference").is_none())
    );
    // A genuinely new pair cannot bypass a spent strategy.
    for _ in 0..2 {
        run(
            &mut row,
            &p,
            t + 720,
            observe(vec![
                item("d", "Another update", "normal"),
                facts()[1].clone(),
            ]),
        );
    }
    run(
        &mut row,
        &p,
        t + 720,
        json!({"report":"No budget","agenda":[ask("Another?",["d","b"],"upgrade")]}),
    );
    assert_eq!(
        show(&row, &p)["team"]["cycles"][0]["agenda"]["dismissed"],
        1
    );
    assert_eq!(row.attempts, 15);
}

#[test]
fn verified_answer_completes_only_its_target_and_replacement_reopens_without_refund() {
    let mut p = plan_with(3);
    p.team
        .as_mut()
        .unwrap()
        .strategy
        .as_mut()
        .unwrap()
        .milestones
        .truncate(1);
    let t = start();
    let mut row = propose(
        &p,
        t,
        vec![
            ask(FIRST, ["a", "b"], "upgrade"),
            ask("Which release?", ["b", "c"], "upgrade"),
        ],
    );
    survey(&mut row, &p, t + 240);
    answer(&mut row, &p, t + 240);
    let prompt = report(&mut row, &p, t + 240);
    assert!(prompt.contains("upgrade-result") && prompt.contains("satisfied"));
    let v = review(&row);
    assert_eq!(v["strategy"]["action"], "complete");
    assert_eq!(v["strategy"]["satisfied"], 1);
    assert_eq!(
        v["strategy"]["milestones"][0]["last_answer"],
        "upgrade-result"
    );
    assert!(
        v["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["status"] == "superseded")
    );
    let corrected = item("upgrade-result", "A later version is required", "normal");
    run(&mut row, &p, t + 480, observe(vec![corrected.clone()]));
    let task = run(&mut row, &p, t + 480, observe(vec![]));
    assert!(!task.contains(UPGRADE));
    assert!(matches!(pending(&row), Work::Verify { .. }));
    run(&mut row, &p, t + 480, json!({"findings":[corrected]}));
    report(&mut row, &p, t + 480);
    let v = review(&row);
    assert_eq!(v["strategy"]["milestones"][0]["gap"], "replaced");
    assert_eq!(v["strategy"]["action"], "seek_evidence");
    assert_eq!(v["strategy"]["remaining"], 2);
    assert_eq!(v["strategy"]["milestones"][0]["accept_proposals"], true);
}

fn feedback(row: &Record, op: Rating) -> Ratings {
    let mut ratings = Ratings::new();
    let list = row.learning_feedback(&mut ratings, None).unwrap();
    let reference = list["findings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["key"] == "upgrade-result")
        .unwrap()["reference"]
        .as_str()
        .unwrap();
    row.learning_feedback(&mut ratings, Some((reference, op)))
        .unwrap();
    ratings
}

#[test]
fn owner_challenge_and_clear_cannot_reactivate_an_already_satisfied_goal() {
    let p = plan_with(4);
    let t = start();
    let mut row = propose(&p, t, vec![ask(FIRST, ["a", "b"], "upgrade")]);
    survey(&mut row, &p, t + 240);
    answer(&mut row, &p, t + 240);
    report(&mut row, &p, t + 240);
    let mut ballot = Default::default();
    let challenged = row
        .agenda_review(&mut ballot, None, &feedback(&row, Rating::Disputed))
        .unwrap();
    assert_eq!(challenged["strategy"]["milestones"][0]["gap"], "disputed");
    let ratings = feedback(&row, Rating::Irrelevant);
    let observations = observe(vec![item("d", "Alternative", "normal"), facts()[1].clone()]);
    let (i, _) = row
        .claim_with_inputs(&p, at(t + 480), &Default::default(), &ratings, &[])
        .unwrap();
    row.finish_team(
        i,
        at(t + 480),
        Outcome::Succeeded,
        observations.to_string(),
        Some(Usage::default()),
    )
    .unwrap();
    run(&mut row, &p, t + 480, observations);
    run(
        &mut row,
        &p,
        t + 480,
        json!({"report":"New question","agenda":[ask("Another?",["d","b"],"upgrade")]}),
    );
    assert_eq!(review(&row)["items"][0]["will_start"], true);
    let clear = feedback(&row, Rating::Clear);
    let preview = row.agenda_review(&mut ballot, None, &clear).unwrap();
    assert_eq!(preview["items"][0]["status"], "blocked");
    assert_eq!(preview["strategy"]["milestones"][0]["status"], "satisfied");
    let (i, _) = row
        .claim_with_inputs(&p, at(t + 720), &Default::default(), &clear, &[])
        .unwrap();
    row.finish_team(
        i,
        at(t + 720),
        Outcome::Succeeded,
        observe(vec![]).to_string(),
        Some(Usage::default()),
    )
    .unwrap();
    run(&mut row, &p, t + 720, observe(vec![]));
    report(&mut row, &p, t + 720);
    assert_eq!(review(&row)["strategy"]["spent"], 1);
}

#[test]
fn changing_only_notification_preferences_preserves_both_agenda_formats_and_receipts() {
    for strategic in [false, true] {
        let mut p = plan_with(4);
        let mut proposal = ask(FIRST, ["a", "b"], "upgrade");
        if !strategic {
            p.team.as_mut().unwrap().strategy = None;
            proposal.as_object_mut().unwrap().remove("milestone");
        }
        let t = start();
        let mut row = propose(&p, t, vec![proposal]);
        let id = review(&row)["items"][0]["id"].clone();
        for (n, notify) in [Notify::High, Notify::Off, Notify::All]
            .into_iter()
            .enumerate()
        {
            let time = t + (n as i64 + 1) * 240;
            p.tracking.as_mut().unwrap().notify = notify;
            survey(&mut row, &p, time);
            if n < 2 {
                run(&mut row, &p, time, json!({"findings":[]}));
            }
            report(&mut row, &p, time);
            assert_eq!(review(&row)["items"][0]["id"], id);
        }
    }
}

#[test]
fn preview_expires_anchors_before_offering_a_decision_or_a_direction() {
    let mut p = plan_with(3);
    p.team
        .as_mut()
        .unwrap()
        .patrol
        .as_mut()
        .unwrap()
        .recheck_after_secs = 30;
    let t = Timestamp::now().as_second() - now().as_second() - 2;
    let row = two(&p, t);
    let v = review(&row);
    assert_eq!(v["strategy"]["action"], "seek_evidence");
    assert!(
        v["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|i| i["status"] == "invalidated")
    );
}

#[test]
fn distinct_milestones_can_investigate_one_pair_but_rewording_the_same_goal_merges() {
    let p = plan_with(3);
    let t = start();
    let shared = ask(SECOND, ["a", "b"], "format");
    let mut row = propose(
        &p,
        t,
        vec![shared.clone(), ask(FIRST, ["b", "a"], "upgrade")],
    );
    assert_eq!(review(&row)["items"].as_array().unwrap().len(), 2);
    survey(&mut row, &p, t + 240);
    answer(&mut row, &p, t + 240);
    report(&mut row, &p, t + 240);
    let result = review(&row);
    assert_eq!(result["strategy"]["satisfied"], 1);
    assert_eq!(result["strategy"]["focus"], "format");
    assert_eq!(result["strategy"]["remaining"], 2);
    survey(&mut row, &p, t + 480);
    let prompt = run(&mut row, &p, t + 480, json!({"findings":[]}));
    assert!(prompt.contains(SECOND) && prompt.contains("domain \"alpha\""));
    report(&mut row, &p, t + 480);
    let merged = propose(
        &p,
        t,
        vec![shared, ask("Another framing?", ["b", "a"], "format")],
    );
    assert_eq!(review(&merged)["items"].as_array().unwrap().len(), 1);
    assert_eq!(
        show(&merged, &p)["team"]["cycles"][0]["agenda"]["merged"],
        1
    );
}

#[test]
fn domain_coverage_identifies_missing_evidence_and_disputes_without_borrowing_other_domains() {
    let p = plan_with(4);
    let t = start();
    let mut row = Record::new(&p, now());
    let private = item("private", "Unique alpha evidence", "normal");
    run(&mut row, &p, t, observe(vec![private]));
    run(&mut row, &p, t, observe(vec![]));
    report(&mut row, &p, t);
    let view = review(&row);
    let goals = &view["strategy"]["milestones"];
    assert_eq!(goals[0]["coverage"]["gaps"], json!(["no_current_evidence"]));
    assert_eq!(goals[1]["coverage"]["gaps"], json!(["limited_sources"]));
    assert_eq!(goals[1]["coverage"]["hosts"], 1);
    let mut ratings = Ratings::new();
    let list = row.learning_feedback(&mut ratings, None).unwrap();
    let key = list["findings"][0]["reference"].as_str().unwrap();
    row.learning_feedback(&mut ratings, Some((key, Rating::Disputed)))
        .unwrap();
    let next = row
        .agenda_review(&mut Default::default(), None, &ratings)
        .unwrap();
    assert_eq!(next["strategy"]["milestones"][1]["coverage"]["disputed"], 1);
    let (i, _) = row
        .claim_with_inputs(&p, at(t + 240), &Default::default(), &ratings, &[])
        .unwrap();
    row.finish_team(
        i,
        at(t + 240),
        Outcome::Succeeded,
        observe(vec![]).to_string(),
        Some(Usage::default()),
    )
    .unwrap();
    let beta = run(&mut row, &p, t + 240, observe(vec![]));
    assert!(beta.contains("no_current_evidence") && beta.contains(UPGRADE));
    assert!(!beta.contains("Unique alpha evidence") && !beta.contains(FORMAT));
}

#[test]
fn strategy_stops_before_soliciting_approval_for_an_unfundable_probe() {
    let mut p = plan_with(3);
    p.max_runs = Some(7);
    let t = start();
    let mut row = two(&p, t);
    let result = review(&row);
    assert!(row.next_due.is_some());
    assert_eq!(result["strategy"]["action"], "stop");
    assert_eq!(result["strategy"]["limit"], "attempt_limit");
    assert_eq!(result["strategy"]["remaining"], 3);
    assert_eq!(result["items"], json!([]));
    survey(&mut row, &p, t + 240);
    report(&mut row, &p, t + 240);
    assert_eq!(row.attempts, 6);
    assert!(row.next_due.is_none());

    // At exactly five remaining attempts, the probe is authorized and
    // must replay correctly even after its final report uses the last one.
    p.max_runs = Some(8);
    let mut row = two(&p, t);
    survey(&mut row, &p, t + 240);
    answer(&mut row, &p, t + 240);
    report(&mut row, &p, t + 240);
    let result = review(&restored(&row));
    assert_eq!(row.attempts, 8);
    assert_eq!(result["strategy"]["satisfied"], 1);
    assert_eq!(result["strategy"]["limit"], "attempt_limit");
    assert_eq!(result["strategy"]["spent"], 1);
}
