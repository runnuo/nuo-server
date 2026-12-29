//! Rust 2024 public trial. Replay the evidence and decisions with a fixed
//! clock between cycles. Report prose and model usage are immaterial here.
use super::{
    evolution::{preview, start, vote},
    patrol::{at, observe, report, run},
    *,
};
use crate::schedules::signals::{AgendaAction, StrategyAction};

const BLOG: &str = "https://blog.rust-lang.org/2025/02/20/Rust-1.85.0/";
const GUIDE: &str = "https://doc.rust-lang.org/edition-guide/rust-2024/index.html";
const TRANSITION: &str = "https://doc.rust-lang.org/edition-guide/editions/transitioning-an-existing-project-to-a-new-edition.html";
const OBJECTIVE: &str =
    "Find the Cargo command for preparing an existing project for a new edition.";
const QUESTION: &str = "Which command prepares an existing project for an edition upgrade?";

fn trial() -> Schedule {
    let example: toml::Table = toml::from_str(include_str!(
        "../../../../docs/examples/scouts/strategy-trial.toml"
    ))
    .unwrap();
    let mut p: Schedule = example["schedules"][0].clone().try_into().unwrap();
    assert!(!p.enabled);
    p.enabled = true;
    p.validate().unwrap();
    p
}

fn fact(key: &str, summary: &str, url: &str) -> Value {
    json!({"key":key, "summary":summary, "url":url, "priority":"normal"})
}

fn surveys(row: &mut Record, p: &Schedule, t: i64, decisions: &Decisions, impact: bool) {
    let (i, assignment) = row.allocate_team(p, at(t), decisions, &[]).unwrap();
    assert_eq!(i, 0);
    assert!(assignment.prompt.contains(r#"domain "announcement""#));
    // The owner mentions migration even before approval. Only the host's
    // scoped gap data should trigger the extra observation on the same page.
    let guidance = assignment.prompt.strip_prefix(&p.prompt).unwrap();
    assert_eq!(guidance.contains(OBJECTIVE), impact);
    let mut items = vec![fact(
        "release-date",
        "Rust 1.85.0 was announced on 2025-02-20.",
        BLOG,
    )];
    if impact {
        items.push(fact(
            "edition-impact",
            "Rust 2024 requires unsafe extern blocks.",
            BLOG,
        ));
    }
    *row = restored(row);
    row.finish_team(
        i,
        at(t),
        Outcome::Succeeded,
        observe(items).to_string(),
        Some(Usage::default()),
    )
    .unwrap();
    *row = restored(row);
    let guide = run(
        row,
        p,
        t,
        observe(vec![fact(
            "edition-release",
            "Rust 1.85.0 stabilized the 2024 edition.",
            GUIDE,
        )]),
    );
    assert!(guide.contains(r#"domain "guide""#));
    assert!(!guide.contains(OBJECTIVE));
}

fn ask(row: &mut Record, p: &Schedule, t: i64, question: &str) -> String {
    assert_eq!(pending(row), Work::Synthesize);
    run(
        row,
        p,
        t,
        json!({"report":"Migration command still open.","agenda":[{
            "milestone":"migration","question":question,"keys":["edition-impact","edition-release"]
        }]}),
    )
}

fn blank_reply(row: &mut Record, p: &Schedule, t: i64) -> Dispatch {
    let (i, dispatch) = row.claim_team(p, at(t)).unwrap();
    *row = restored(row);
    row.finish_team(
        i,
        at(t),
        Outcome::Succeeded,
        "   ".into(),
        Some(Usage::default()),
    )
    .unwrap();
    *row = restored(row);
    let turn = &row.team.as_ref().unwrap().turns[i];
    assert_eq!(turn.settled.as_ref().unwrap().outcome, Outcome::Failed);
    dispatch
}

fn migration_command() -> Value {
    fact(
        "migration-command",
        "The guide recommends cargo fix --edition.",
        TRANSITION,
    )
}

fn awaiting_verification(p: &Schedule, t: i64) -> Record {
    let mut row = Record::new(p, now());
    surveys(&mut row, p, t, &Default::default(), false);
    run(
        &mut row,
        p,
        t,
        json!({"report":"Edition and release date established.",
            "revision":{"action":"add","from":[],"keys":["edition-release","release-date"],
                "to":[{"id":"migration","domain":"announcement","weight":1,"objective":OBJECTIVE}],
                "rationale":"Check how existing projects migrate to the stabilized edition."}
        }),
    );
    let mut owner = Decisions::default();
    assert_eq!(
        vote(&row, &mut owner, StrategyAction::Approve)["revision"]["will_apply"],
        true
    );
    surveys(&mut row, p, t + 60, &owner, true);
    let brief = ask(&mut row, p, t + 60, QUESTION);
    assert!(brief.contains(OBJECTIVE));
    let second = show(&row, p);
    assert_eq!(
        second["team"]["cycles"][0]["changed"],
        json!(["edition-impact"])
    );
    assert_eq!(
        second["team"]["cycles"][1]["changed"],
        json!(["edition-release", "release-date"])
    );
    let agenda = row.agenda_review_with(&mut owner, None).unwrap();
    let issue = &agenda["items"][0];
    assert_eq!(issue["automatic"], false);
    let reference = issue["reference"].as_str().unwrap();
    row.agenda_review_with(&mut owner, Some((reference, AgendaAction::Approve)))
        .unwrap();

    surveys(&mut row, p, t + 120, &owner, true);
    let proposal = json!({"findings":[migration_command()]});
    let probe = run(&mut row, p, t + 120, proposal);
    assert!(probe.contains(QUESTION) && probe.contains(OBJECTIVE));
    assert!(probe.contains(BLOG) && probe.contains(GUIDE));
    row
}

#[test]
fn a_failed_report_preserves_a_verified_answer_without_counting_it_as_a_survey() {
    let p = trial();
    let t = start();
    let mut row = awaiting_verification(&p, t);
    let command = migration_command();
    run(&mut row, &p, t + 120, json!({"findings":[command]}));
    assert_eq!(pending(&row), Work::Synthesize);
    blank_reply(&mut row, &p, t + 120);
    let view = show(&row, &p);
    let team = &view["team"];
    let cycle = &team["cycles"][0];
    assert_eq!(cycle["reason"], "report_failed");
    assert!(cycle["report"].is_null());
    assert_eq!(cycle["sources"]["observations"], 3);
    assert_eq!(team["sources"]["migration-command"]["survey_domains"], 0);
    assert_eq!(cycle["changed"], json!(["migration-command"]));
    assert_eq!(view["latest_change"]["findings"], json!([command]));
    assert_eq!(team["agenda"]["items"][0]["status"], "resolved");
    assert_eq!(team["strategy"]["satisfied"], 1);
    assert_eq!(team["strategy"]["spent"], 1);
    assert_eq!(row.attempts, 11);
}

#[test]
fn an_empty_independent_check_cannot_publish_a_command_or_reset_a_reworded_question() {
    let p = trial();
    let t = start();
    let mut row = awaiting_verification(&p, t);
    let before = show(&row, &p);
    let issue = &before["team"]["agenda"]["items"][0];
    let command = migration_command();
    let proposal = json!({"findings":[command]});
    // The verification reply was whitespace after a truncated page read.
    let check = blank_reply(&mut row, &p, t + 120);
    assert_eq!(check.role, "reviewer");
    assert!(check.prompt.contains(TRANSITION) && check.prompt.contains(QUESTION));
    let synthesis = ask(
        &mut row,
        &p,
        t + 120,
        "Which Cargo command prepares an existing crate for migration?",
    );
    assert!(!synthesis.contains("cargo fix --edition"));
    let third = show(&row, &p);
    let team = &third["team"];
    assert_eq!(row.attempts, 11);
    assert_eq!(team["cycles"][0]["changed"], json!([]));
    assert_eq!(team["cycles"][0]["agenda"]["merged"], 1);
    assert_eq!(team["exploration"]["latest"]["outcome"], "unconfirmed");
    assert_eq!(team["strategy"]["spent"], 1);
    assert_eq!(team["strategy"]["satisfied"], 0);
    assert!(team["knowledge"]["migration-command"].is_null());
    assert_eq!(third["latest_change"], before["latest_change"]);
    assert!(row.alerts[0].findings.is_empty());
    let items = team["agenda"]["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["id"], issue["id"]);
    assert_eq!(items[0]["status"], "deprioritized");
    assert_eq!(items[0]["probes"], 1);

    // The retry rotates to the guide domain but retains the approved
    // question, not the rephrased question from the third report.
    surveys(&mut row, &p, t + 180, &Default::default(), true);
    let mut control = restored(&row);
    let retry = blank_reply(&mut row, &p, t + 180);
    assert!(retry.prompt.contains(r#"domain "guide""#));
    assert!(retry.prompt.contains(QUESTION));
    let last = report(&mut row, &p, t + 180);
    assert!(!last.contains("cargo fix --edition"));
    assert_eq!(row.attempts, 15);
    assert!(row.finished(&p));
    let fourth = show(&row, &p);
    assert_eq!(fourth["latest_change"], before["latest_change"]);
    assert!(row.alerts[0].findings.is_empty());
    let team = &fourth["team"];
    assert_eq!(team["cycles"][0]["changed"], json!([]));
    assert_eq!(team["agenda"]["items"][0]["status"], "exhausted");
    assert_eq!(team["agenda"]["items"][0]["id"], issue["id"]);
    assert_eq!(team["exploration"]["latest"]["outcome"], "failed");
    assert!(team["knowledge"]["migration-command"].is_null());
    let review = preview(&row, &mut Default::default());
    let metrics = &review["history"][0]["evaluation"];
    assert_eq!(metrics["attempts"], 3);
    assert_eq!(metrics["probes"], 2);
    assert_eq!(metrics["unconfirmed"], 1);
    assert_eq!(metrics["failed"], 1);
    assert_eq!(metrics["verified"], 0);

    // Counterfactual with a complete page on retry. An unverified earlier
    // observation must not cause the host to discard the very same command.
    run(&mut control, &p, t + 180, proposal.clone());
    assert_eq!(
        pending(&control),
        Work::VerifyDiscovery {
            key: "migration-command".into()
        }
    );
    run(&mut control, &p, t + 180, proposal);
    assert!(report(&mut control, &p, t + 180).contains("cargo fix --edition"));
    let confirmed = show(&control, &p);
    assert_eq!(confirmed["latest_change"]["findings"], json!([command]));
    assert_eq!(
        confirmed["team"]["agenda"]["items"][0]["status"],
        "resolved"
    );
    assert_eq!(confirmed["team"]["strategy"]["spent"], 2);
    assert_eq!(confirmed["team"]["strategy"]["satisfied"], 1);
    assert_eq!(control.attempts, 16);
}
