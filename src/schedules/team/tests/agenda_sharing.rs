use super::{
    patrol::{at, observe, report, run},
    planning::adaptive,
    *,
};
use crate::schedules::team::{exploration as discover, sharing};
use nuo_persistence::config::{Agenda, Exploration};
use nuo_protocol::untrusted::{self, Origin};

const QUESTION: &str = "Which Cargo version first supported the compiler change?";
const COMPILER: &str = "The compiler accepts the new manifest format";
const CARGO: &str = "Cargo validates manifest versions";
const PUBLIC: &str = "https://bulletin.example.org/manifests";
const LOCAL: &str = "https://compiler.example.org/stable";
const TOOLS: &str = "https://cargo.example.org/guide";

fn finding(key: &str, summary: &str, url: &str) -> Value {
    let mut f = item(key, summary, "normal");
    f["url"] = json!(url);
    f
}

fn plans() -> (Schedule, Schedule) {
    let mut source = adaptive(15);
    source.id = "public-patrol".into();
    source.prompt = "PRIVATE_PUBLISHER_OBJECTIVE".into();
    let team = source.team.as_mut().unwrap();
    team.patrol.as_mut().unwrap().runs_per_cycle = 5;
    team.exploration = Some(Exploration {
        publish_verified: true,
        ..Default::default()
    });
    let mut target = adaptive(15);
    let team = target.team.as_mut().unwrap();
    team.patrol.as_mut().unwrap().runs_per_cycle = 5;
    team.exploration = Some(Exploration {
        share_from: Some(source.id.clone()),
        ..Default::default()
    });
    team.agenda = Some(Agenda {
        auto_start: true,
        ..Default::default()
    });
    source.validate().unwrap();
    target.validate().unwrap();
    (source, target)
}

fn published(plan: &Schedule, t: i64, fact: Value) -> Record {
    let mut row = Record::new(plan, at(t));
    for _ in 0..2 {
        run(
            &mut row,
            plan,
            t,
            observe(vec![item("lead", "PRIVATE_SEED", "normal")]),
        );
    }
    for _ in 0..2 {
        run(&mut row, plan, t, json!({"findings":[fact]}));
    }
    report(&mut row, plan, t);
    assert_eq!(discover::exports(&row, at(t)).len(), 1);
    row
}

fn proposed(plan: &Schedule, t: i64) -> Record {
    let mut row = Record::new(plan, at(t));
    let compiler = finding("compiler", COMPILER, LOCAL);
    let cargo = finding("cargo", CARGO, TOOLS);
    let docs = finding(
        "docs",
        "Independent local subject",
        "https://docs.example.org/manual",
    );
    run(&mut row, plan, t, observe(vec![compiler.clone(), docs]));
    run(&mut row, plan, t, observe(vec![compiler, cargo]));
    assert_eq!(pending(&row), Work::Synthesize);
    run(
        &mut row,
        plan,
        t,
        json!({
            "report":"Two related conclusions",
            "agenda":[{"question":QUESTION, "keys":["compiler","cargo"]}]
        }),
    );
    row
}

fn probe(row: &mut Record, plan: &Schedule, t: i64, shared: &[discover::Shared]) -> Dispatch {
    for _ in 0..2 {
        let prompt = run(row, plan, t, observe(vec![]));
        assert!(!prompt.contains(PUBLIC));
    }
    let (i, request) = row
        .claim_with_inputs(
            plan,
            at(t),
            &Default::default(),
            &Default::default(),
            shared,
        )
        .unwrap();
    assert_eq!(i, 2);
    assert_eq!(request.role, "explore");
    assert!(request.meter.is_some());
    *row = restored(row);
    request
}

fn evidence(request: &Dispatch) -> Vec<Value> {
    let task = &request.prompt;
    assert!(!task.contains("PRIVATE_") && !task.contains("private report"));
    let start = task.find("<untrusted ").unwrap();
    let end = task.find("</untrusted>").unwrap() + "</untrusted>".len();
    let frame = untrusted::parse(&task[start..end]).unwrap();
    assert_eq!(frame.origin, Some(Origin::Foreign));
    let data: Value = serde_json::from_str(frame.body).unwrap();
    assert_eq!(data["question"], QUESTION);
    let facts = data["evidence"].as_array().unwrap();
    assert!(facts[..2].contains(&finding("compiler", COMPILER, LOCAL)));
    assert!(facts[..2].contains(&finding("cargo", CARGO, TOOLS)));
    facts.clone()
}

#[test]
fn the_third_observation_requires_a_local_match_and_a_new_key_and_resource() {
    let (source, target) = plans();
    let first = proposed(&target, 0);
    for (fact, include) in [
        (finding("public", COMPILER, PUBLIC), true),
        (finding("public", CARGO, PUBLIC), true),
        (
            finding("public", "Unrelated verified statement", PUBLIC),
            false,
        ),
        (finding("compiler", COMPILER, PUBLIC), false),
        (finding("docs", COMPILER, PUBLIC), false),
        (finding("public", COMPILER, LOCAL), false),
        (
            finding(
                "public",
                COMPILER,
                "https://COMPILER.EXAMPLE.ORG.:443/stable#copy",
            ),
            false,
        ),
        (finding("public", COMPILER, TOOLS), false),
        (
            finding("public", COMPILER, "https://docs.example.org/manual"),
            false,
        ),
    ] {
        let publisher = published(&source, 0, fact.clone());
        let shared = discover::exports(&publisher, at(240));
        assert_eq!(shared.len(), 1);
        let mut row = restored(&first);
        let request = probe(&mut row, &target, 240, &shared);
        let facts = evidence(&request);
        assert_eq!(facts.len(), 2 + usize::from(include), "{fact}");
        assert_eq!(facts.get(2), include.then_some(&fact));
        assert_eq!(row.attempts, 6);
    }
    let mut local = restored(&first);
    assert_eq!(evidence(&probe(&mut local, &target, 240, &[])).len(), 2);
}

#[test]
fn agenda_comparison_shows_only_the_relationship_and_requires_live_sharing() {
    let (source, target) = plans();
    let start = Timestamp::now().as_second() - now().as_second() - 300;
    let row = proposed(&target, start);
    let mut cfg = Config {
        schedules: vec![source.clone(), target],
        ..Default::default()
    };
    let view = row
        .agenda_review(&mut Default::default(), None, &Default::default())
        .unwrap();
    assert_eq!(view["items"][0]["will_start"], true);
    for (summary, url, published_at, relation) in [
        (COMPILER, PUBLIC, start, Some("complementary")),
        (
            COMPILER,
            "https://COMPILER.EXAMPLE.ORG:443/stable#fragment",
            start,
            Some("duplicate"),
        ),
        ("Unrelated", PUBLIC, start, None),
        (COMPILER, PUBLIC, start - 3600, None),
    ] {
        let other = published(&source, published_at, finding("public", summary, url));
        let mut result = view.clone();
        row.agenda_comparison(&cfg, &mut result, |id| {
            assert_eq!(id, source.id);
            Ok(restored(&other))
        });
        let expected: Vec<_> = relation
            .into_iter()
            .map(|label| json!({"schedule":source.id,"key":"public","relation":label}))
            .collect();
        assert_eq!(result["items"][0]["related"], json!(expected));
        assert!(!result.to_string().contains("PRIVATE_"));
        assert!(!result.to_string().contains(PUBLIC));
    }
    cfg.schedules[0].enabled = false;
    let mut hidden = view.clone();
    row.agenda_comparison(&cfg, &mut hidden, |_| {
        panic!("a paused publisher cannot be read")
    });
    assert_eq!(hidden, view);
    cfg.schedules[0].enabled = true;
    cfg.schedules[0].session = "unrelated".into();
    row.agenda_comparison(&cfg, &mut hidden, |_| {
        panic!("a different session cannot be read")
    });
    assert_eq!(hidden, view);
}

#[test]
fn a_shared_clue_does_not_become_local_evidence_or_enter_the_independent_review() {
    let (source, target) = plans();
    let publisher = published(&source, 0, finding("public", COMPILER, PUBLIC));
    let shared = discover::exports(&publisher, at(240));
    let mut row = proposed(&target, 0);
    let task = probe(&mut row, &target, 240, &shared);
    assert_eq!(evidence(&task).len(), 3);
    let answer = json!({"findings":[finding("version", "Cargo 1.90 first supported the change", "https://release.example.org/1.90")]});
    row.finish_team(
        2,
        at(240),
        Outcome::Succeeded,
        answer.to_string(),
        Some(Usage::default()),
    )
    .unwrap();
    row = restored(&row);
    let review = run(&mut row, &target, 240, answer);
    assert!(review.contains(QUESTION) && review.contains("Cargo 1.90"));
    assert!(!review.contains(PUBLIC));
    let synthesis = report(&mut row, &target, 240);
    assert!(synthesis.contains("Cargo 1.90"));
    assert!(!synthesis.contains(PUBLIC));
    assert_eq!(row.attempts, 8);
    let view = show(&row, &target);
    assert!(view["team"]["knowledge"]["version"].is_object());
    assert!(view["team"]["knowledge"]["public"].is_null());
    assert!(!json!(row).to_string().contains(PUBLIC));
}

#[tokio::test]
async fn only_the_probe_receives_public_evidence_and_revocation_blocks_queued_dispatch() {
    let (source, target) = plans();
    let dir = tempfile::tempdir().unwrap();
    let db = PersistenceHandle::spawn(dir.path().join("agenda.db"), None);
    let config = Arc::new(RwLock::new(Config {
        schedules: vec![source.clone(), target.clone()],
        ..Default::default()
    }));
    // Anchor the simulated waves inside the live admission guard's TTL.
    let start = Timestamp::now().as_second() - now().as_second() - 300;
    let next = start + 240;
    let published = published(&source, start, finding("public", COMPILER, PUBLIC));
    let mut publisher = Cursor::load(&db, &source).await.unwrap();
    publisher.record = published;
    publisher.commit(&db).await.unwrap();
    let shared = sharing::read_shared(&config, &db, &target, at(next))
        .await
        .unwrap();
    assert_eq!(shared.len(), 1);
    let mut row = proposed(&target, start);
    let request = probe(&mut row, &target, next, &shared);
    assert_eq!(evidence(&request)[2], finding("public", COMPILER, PUBLIC));
    assert!(!json!(row).to_string().contains(PUBLIC));
    let guard = request.evidence.unwrap();
    assert!(guard.current(&config, &db, &target).await);
    config.write().await.schedules[0].enabled = false;
    assert!(!guard.current(&config, &db, &target).await);
    assert!(
        sharing::read_shared(&config, &db, &target, at(next))
            .await
            .unwrap()
            .is_empty()
    );
    row.finish_team(
        2,
        at(next),
        Outcome::Cancelled,
        "revoked".into(),
        Some(Usage::default()),
    )
    .unwrap();
    row = restored(&row);
    let synthesis = report(&mut row, &target, next);
    assert!(!synthesis.contains(PUBLIC));
    assert_eq!(row.attempts, 7);
    assert!(show(&row, &target)["team"]["knowledge"]["public"].is_null());
}
