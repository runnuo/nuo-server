use super::{
    patrol::{at, observe, report, run},
    planning::adaptive,
    *,
};

const FIRST: &str = "https://news.example/announcement";
const OTHER: &str = "https://docs.example/edition";

fn citation(url: &str, priority: &str) -> Value {
    let mut claim = item("edition", "Stable release", priority);
    claim["url"] = json!(url);
    claim
}

fn baseline(p: &Schedule) -> Record {
    let mut row = Record::new(p, now());
    run(&mut row, p, 0, observe(vec![citation(FIRST, "high")]));
    run(&mut row, p, 0, observe(vec![citation(OTHER, "normal")]));
    let prompt = report(&mut row, p, 0);
    assert!(prompt.contains(OTHER) && prompt.contains(FIRST));
    assert_eq!(row.latest_change.as_ref().unwrap().findings[0].url, FIRST);
    row
}

#[test]
fn priority_drift_cannot_republish_a_still_supported_source_but_disappearance_can() {
    let p = adaptive(12);
    let mut row = baseline(&p);
    for (time, urgency) in [(240, "high"), (480, "low")] {
        run(&mut row, &p, time, observe(vec![citation(FIRST, urgency)]));
        run(&mut row, &p, time, observe(vec![citation(OTHER, "high")]));
        let prompt = report(&mut row, &p, time);
        assert!(prompt.contains(OTHER) && prompt.contains(FIRST));
        let team = &show(&row, &p)["team"];
        assert_eq!(team["cycles"][0]["changed"], json!([]));
        assert_eq!(team["knowledge"]["edition"]["current"]["url"], FIRST);
        assert_eq!(team["knowledge"]["edition"]["verified_at"], json!(at(0)));
        assert_eq!(team["knowledge"]["edition"]["domains"], json!(["alpha"]));
        assert_eq!(team["sources"]["edition"]["distinct_hosts"], 2);
        assert_eq!(team["planning"]["reason"], "quiet");
        assert_eq!(row.latest_change.as_ref().unwrap().attempt, 3);
        assert!(row.alerts[0].findings.is_empty());
    }
    run(&mut row, &p, 720, observe(vec![]));
    run(&mut row, &p, 720, observe(vec![citation(OTHER, "normal")]));
    report(&mut row, &p, 720);
    let team = &show(&row, &p)["team"];
    assert_eq!(team["cycles"][0]["changed"], json!(["edition"]));
    assert_eq!(team["knowledge"]["edition"]["previous"]["url"], FIRST);
    assert_eq!(team["knowledge"]["edition"]["current"]["url"], OTHER);
    assert_eq!(team["knowledge"]["edition"]["domains"], json!(["beta"]));
}

#[test]
fn a_pre_upgrade_sleeping_cycle_keeps_its_receipt_until_rollover() {
    let p = adaptive(12);
    let mut row = baseline(&p);
    let (i, _) = row.claim_team(&p, at(240)).unwrap();
    let mut saved = json!(&row);
    saved["team"]["archive"]
        .as_object_mut()
        .unwrap()
        .remove("stable_citations");
    row = Record::parse("schedule:v1:research", &saved.to_string()).unwrap();
    row.finish_team(
        i,
        at(240),
        Outcome::Succeeded,
        observe(vec![citation(FIRST, "high")]).to_string(),
        Some(Usage::default()),
    )
    .unwrap();
    run(&mut row, &p, 240, observe(vec![citation(OTHER, "high")]));
    report(&mut row, &p, 240);
    assert_eq!(row.latest_change.as_ref().unwrap().findings[0].url, OTHER);
    let mut saved = json!(&row);
    saved["team"]["archive"]
        .as_object_mut()
        .unwrap()
        .remove("stable_citations");
    row = Record::parse("schedule:v1:research", &saved.to_string()).unwrap();
    run(&mut row, &p, 480, observe(vec![citation(FIRST, "high")]));
    run(&mut row, &p, 480, observe(vec![citation(OTHER, "normal")]));
    report(&mut row, &p, 480);
    assert_eq!(row.latest_change.as_ref().unwrap().attempt, 6);
    assert_eq!(
        show(&row, &p)["team"]["knowledge"]["edition"]["current"]["url"],
        OTHER
    );
}

#[test]
fn persisted_challenge_quarantines_only_that_key_before_the_wave_finishes() {
    let p = adaptive(10);
    let mut row = Record::new(&p, now());
    let old = item("edition", "old", "normal");
    run(
        &mut row,
        &p,
        0,
        observe(vec![old.clone(), item("unrelated", "safe", "normal")]),
    );
    run(&mut row, &p, 0, observe(vec![]));
    report(&mut row, &p, 0);
    let available = |row: &Record| {
        let mut change = row.latest_change.clone().unwrap();
        row.team
            .as_ref()
            .unwrap()
            .filter_change(&mut change, at(240));
        change
            .findings
            .into_iter()
            .map(|f| f.key)
            .collect::<Vec<_>>()
    };
    assert_eq!(available(&row), ["edition", "unrelated"]);
    run(
        &mut row,
        &p,
        240,
        observe(vec![item("edition", "challenge", "normal")]),
    );
    assert_eq!(available(&row), ["unrelated"]);
    let team = &show(&row, &p)["team"];
    assert_eq!(team["board"]["edition"]["status"], "disputed");
    assert_eq!(team["sources"]["edition"]["disagreement"], true);
    assert_eq!(team["knowledge"]["edition"]["current"], old);
    run(&mut row, &p, 240, observe(vec![]));
    run(&mut row, &p, 240, json!({"findings":[old]}));
    assert_eq!(available(&row), ["unrelated"]);
    report(&mut row, &p, 240);
    assert_eq!(available(&row), ["edition", "unrelated"]);
    assert_eq!(row.latest_change.as_ref().unwrap().attempt, 3);
}

#[test]
fn an_echo_cannot_replace_a_source_supplied_by_initial_surveys() {
    let p = adaptive(9);
    let mut row = Record::new(&p, now());
    run(
        &mut row,
        &p,
        0,
        json!({"findings":[citation(FIRST,"normal")],"leads":[{"key":"edition","domain":"beta"}]}),
    );
    run(&mut row, &p, 0, observe(vec![citation(FIRST, "normal")]));
    run(
        &mut row,
        &p,
        0,
        json!({"findings":[citation(OTHER,"high")]}),
    );
    let prompt = report(&mut row, &p, 0);
    assert!(!prompt.contains(OTHER));
    let team = &show(&row, &p)["team"];
    assert_eq!(team["sources"]["edition"]["diversity"], "same_url");
    assert_eq!(team["board"]["edition"]["conclusion"]["url"], FIRST);
    assert_eq!(
        team["board"]["edition"]["follow_up"]["result"]["url"],
        OTHER
    );
}

#[test]
fn two_source_field_trial_preserves_observations_despite_an_unrelated_lead() {
    use crate::schedules::signals::{Vote, Votes};
    use patrol::run_with_votes;
    let mut p = adaptive(7);
    let example: toml::Table = toml::from_str(include_str!(
        "../../../../docs/examples/scouts/field-trial.toml"
    ))
    .unwrap();
    let trial: Schedule = example["schedules"][0].clone().try_into().unwrap();
    trial.validate().unwrap();
    assert!(!trial.enabled);
    p.prompt = trial.prompt;
    p.role = trial.role;
    p.team = trial.team;
    p.every_secs = trial.every_secs;
    p.max_runs = trial.max_runs;
    p.validate().unwrap();
    let mut row = Record::new(&p, now());
    let release = |url: &str, priority: &str| {
        json!({
            "key":"edition-release","summary":"Rust 1.85.0 stabilized the 2024 edition.",
            "url":url,"priority":priority
        })
    };
    let blog = "https://blog.rust-lang.org/2025/02/20/Rust-1.85.0/";
    let guide = "https://doc.rust-lang.org/edition-guide/rust-2024/index.html";
    let impact = json!({
        "key":"edition-impact","priority":"normal","url":blog,
        "summary":"The announcement states that Rust 2024 requires `extern` blocks to use the `unsafe` keyword, a language change existing projects must account for when opting into the edition."
    });
    let mut announcement = observe(vec![release(blog, "normal"), impact]);
    run(&mut row, &p, 0, announcement.clone());
    run(&mut row, &p, 0, observe(vec![release(guide, "normal")]));
    let synthesis = run(
        &mut row,
        &p,
        0,
        json!({
            "report":"Two citations and a gap in migration coverage.",
            "proposals":[{"action":"add","key":"edition-impact","domain":"migration","rationale":"Investigate the upgrade procedure."}]
        }),
    );
    assert!(synthesis.contains("additional_citations") && synthesis.contains(guide));
    let mut votes = Votes::new();
    let v = row.governance_review_at(&mut votes, None, at(0)).unwrap();
    let id = v["proposals"][0]["id"].as_str().unwrap();
    row.governance_review_at(&mut votes, Some((Vote::Approve, id)), at(0))
        .unwrap();
    announcement["leads"] = json!([{"key":"edition-migration","domain":"migration"}]);
    run_with_votes(&mut row, &p, 60, announcement, &votes);
    run(&mut row, &p, 60, observe(vec![release(guide, "high")]));
    let upgrade = json!({
        "key":"edition-migration","priority":"normal",
        "url":"https://doc.rust-lang.org/edition-guide/editions/transitioning-an-existing-project-to-a-new-edition.html",
        "summary":"The Cargo command `cargo fix --edition` helps upgrade an existing project by automatically updating source code for the next edition."
    });
    run(&mut row, &p, 60, observe(vec![upgrade]));
    let prompt = report(&mut row, &p, 60);
    assert!(
        prompt.contains("cargo fix --edition") && prompt.contains(guide) && prompt.contains(blog)
    );
    let t = &show(&row, &p)["team"];
    assert_eq!(t["sources"]["edition-release"]["distinct_hosts"], 2);
    assert_eq!(t["cycles"][0]["changed"], json!(["edition-migration"]));
    assert_eq!(t["dismissed_leads"], json!({"announcement":1}));
    assert_eq!(t["governance"]["revision"], 1);
    assert_eq!(t["cycles"][1]["sources"]["multi_host_keys"], 1);
    assert_eq!(
        t["cycles"][0]["sources"],
        json!({
            "observations":4,"matching":4,"dissenting":0,"unresolved":0,
            "repeated_urls":0,"multi_host_keys":1,"dismissed_leads":1
        })
    );
    let mut forged = json!(row);
    forged["team"]["archive"]["cycles"][0]["sources"]["multi_host_keys"] = json!(8);
    assert!(Record::parse("schedule:v1:research", &forged.to_string()).is_err());
    assert_eq!(
        t["governance"]["lifetime_quality"]["announcement"]["failed"],
        0
    );
    assert_eq!(t["board"]["edition-migration"]["nominations"], json!({}));
    assert_eq!(row.attempts, 7);
    assert!(row.finished(&p));
}
