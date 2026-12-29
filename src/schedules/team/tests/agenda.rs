use super::{
    patrol::{at, observe, report, run},
    planning::adaptive,
    *,
};
use crate::schedules::signals::{AgendaAction, AgendaVotes};
use nuo_persistence::config::Agenda;

const QUESTION: &str = "What did the migration cost?";
fn policy(auto_start: bool) -> Schedule {
    let mut p = adaptive(70);
    let team = p.team.as_mut().unwrap();
    team.exploration = Some(Default::default());
    team.agenda = Some(Agenda {
        auto_start,
        ..Default::default()
    });
    team.patrol.as_mut().unwrap().runs_per_cycle = 5;
    p.validate().unwrap();
    p
}

fn start() -> i64 {
    Timestamp::now().as_second() - now().as_second() - 3000
}

fn facts() -> [Value; 2] {
    let mut b = item("b", "Build migration", "normal");
    b["url"] = json!("https://build.example.org/b");
    [item("a", "Language update", "normal"), b]
}

fn ask(row: &mut Record, p: &Schedule, t: i64) {
    let task = run(
        row,
        p,
        t,
        json!({"report":"private report","agenda":[{"question":QUESTION,"keys":["b","a"]}]}),
    );
    assert!(task.contains("agenda"));
}

fn proposed(p: &Schedule, t: i64) -> Record {
    let mut row = Record::new(p, now());
    for _ in 0..2 {
        run(&mut row, p, t, observe(facts().into()));
    }
    ask(&mut row, p, t);
    row
}

fn view(row: &Record) -> Value {
    row.agenda_review(&mut Default::default(), None, &Default::default())
        .unwrap()
}

fn vote(row: &Record, action: AgendaAction) -> AgendaVotes {
    let mut votes = AgendaVotes::new();
    let v = view(row);
    let reference = v["items"][0]["reference"].as_str().unwrap();
    row.agenda_review(&mut votes, Some((reference, action)), &Default::default())
        .unwrap();
    votes
}

fn next(row: &mut Record, p: &Schedule, t: i64, votes: &AgendaVotes) {
    let (i, req) = row
        .allocate(
            p,
            at(t),
            &Default::default(),
            &Default::default(),
            votes,
            &[],
        )
        .unwrap();
    assert!(!req.prompt.contains(QUESTION));
    *row = restored(row);
    assert_eq!(view(row)["open"], false);
    row.finish_team(
        i,
        at(t),
        Outcome::Succeeded,
        observe(vec![]).to_string(),
        Some(Usage {
            requests: 1,
            ..Default::default()
        }),
    )
    .unwrap();
    run(row, p, t, observe(vec![]));
}

#[test]
fn approval_only_applies_at_the_matching_boundary_and_an_answer_requires_verification() {
    let p = policy(false);
    let t = start();
    let mut row = proposed(&p, t);
    let initial = view(&row);
    let issue = &initial["items"][0];
    assert_eq!(issue["keys"], json!(["a", "b"]));
    assert_eq!(issue["will_start"], false);
    let stale = vote(&row, AgendaAction::Approve);
    next(&mut row, &p, t + 240, &Default::default());
    report(&mut row, &p, t + 240);
    next(&mut row, &p, t + 480, &stale);
    report(&mut row, &p, t + 480);
    assert_eq!(view(&row)["items"][0]["status"], "proposed");
    let mut votes = vote(&row, AgendaAction::Approve);
    assert!(
        row.agenda_review(
            &mut votes,
            Some((issue["reference"].as_str().unwrap(), AgendaAction::Reject)),
            &Default::default()
        )
        .is_err()
    );
    next(&mut row, &p, t + 720, &votes);
    assert_eq!(view(&row)["items"][0]["decision"], "approved");
    let answer = json!({"findings":[item("cost","Migration cost 3 days","normal")]});
    let probe = run(&mut row, &p, t + 720, answer.clone());
    assert!(
        probe.contains(QUESTION)
            && probe.contains("Language update")
            && probe.contains("Build migration")
    );
    assert!(!probe.contains("private report"));
    let check = run(&mut row, &p, t + 720, answer);
    assert!(
        check.contains(QUESTION)
            && check.contains("Migration cost 3 days")
            && !check.contains("Language update")
    );
    report(&mut row, &p, t + 720);
    let current = view(&row);
    let resolved = &current["items"][0];
    assert_eq!(resolved["status"], "resolved");
    assert_eq!(resolved["result"], "cost");
    assert_eq!(resolved["probes"], 1);
    assert_eq!(resolved["id"], issue["id"]);
    assert_eq!(row.attempts, 14);
    assert_eq!(show(&row, &p)["team"]["usage"]["requests"], 14);
    next(&mut row, &p, t + 960, &votes);
    report(&mut row, &p, t + 960);
}

#[test]
fn automatic_starts_require_extra_support_and_respect_rejection_and_stop() {
    let p = policy(true);
    let t = start();
    for same_host in [false, true] {
        let mut row = Record::new(&p, now());
        let [a, mut b] = facts();
        let mut second = vec![];
        if same_host {
            b["url"] = json!("https://EXAMPLE.ORG.:443/v");
            second.push(a.clone());
        }
        run(&mut row, &p, t, observe(vec![a]));
        second.push(b);
        run(&mut row, &p, t, observe(second));
        ask(&mut row, &p, t);
        assert_eq!(view(&row)["items"][0]["will_start"], false);
        next(&mut row, &p, t + 240, &Default::default());
        report(&mut row, &p, t + 240);
    }
    let mut row = proposed(&p, t);
    assert_eq!(view(&row)["items"][0]["will_start"], true);
    let rejected = vote(&row, AgendaAction::Reject);
    let mut other = restored(&row);
    next(&mut other, &p, t + 240, &rejected);
    report(&mut other, &p, t + 240);
    assert_eq!(view(&other)["items"][0]["status"], "rejected");

    next(&mut row, &p, t + 240, &Default::default());
    assert_eq!(view(&row)["items"][0]["decision"], "automatic");
    run(&mut row, &p, t + 240, json!({"findings":[]}));
    report(&mut row, &p, t + 240);
    assert_eq!(view(&row)["items"][0]["status"], "deprioritized");
    let stop = vote(&row, AgendaAction::Stop);
    next(&mut row, &p, t + 480, &stop);
    report(&mut row, &p, t + 480);
    assert_eq!(view(&row)["items"][0]["status"], "stopped");
}

#[test]
fn missing_or_single_domain_evidence_cannot_fund_work_and_duplicate_pairs_merge() {
    let p = policy(true);
    let t = start();
    let mut row = Record::new(&p, now());
    run(&mut row, &p, t, observe(facts().into()));
    run(&mut row, &p, t, observe(vec![]));
    run(
        &mut row,
        &p,
        t,
        json!({"report":"ok","agenda":[
            {"question":"One scout only?","keys":["a","b"]},
            {"question":"Invented?","keys":["b","fake"]}
        ]}),
    );
    let detail = show(&row, &p);
    assert_eq!(detail["team"]["cycles"][0]["agenda"]["dismissed"], 2);
    assert_eq!(view(&row)["items"], json!([]));

    let mut row = proposed(&p, t);
    for _ in 0..2 {
        run(
            &mut row,
            &p,
            t + 240,
            observe(vec![
                item("alias", "Language    update", "high"),
                facts()[1].clone(),
            ]),
        );
    }
    run(&mut row, &p, t + 240, json!({"findings":[]}));
    run(
        &mut row,
        &p,
        t + 240,
        json!({"report":"ok","agenda":[{"question":"Try again?","keys":["alias","b"]}]}),
    );
    assert_eq!(show(&row, &p)["team"]["cycles"][0]["agenda"]["merged"], 1);
    assert_eq!(view(&row)["items"].as_array().unwrap().len(), 1);
    assert_eq!(view(&row)["items"][0]["probes"], 1);
}

#[test]
fn unsuccessful_probes_rotate_then_stop_even_across_eviction_and_replay() {
    let p = policy(true);
    let t = start();
    let mut row = proposed(&p, t);
    for n in 1..=13 {
        let time = t + 240 * n;
        next(&mut row, &p, time, &Default::default());
        if n == 1 {
            let (i, request) = row.claim_team(&p, at(time)).unwrap();
            assert!(request.prompt.contains("domain \"alpha\""));
            row.finish_team(
                i,
                at(time),
                Outcome::Failed,
                "failed".into(),
                Some(Usage::default()),
            )
            .unwrap();
            row = restored(&row);
        } else if n == 2 {
            let task = run(
                &mut row,
                &p,
                time,
                json!({"findings":[item("candidate","New claim","normal")]}),
            );
            assert!(task.contains("domain \"beta\""));
            run(&mut row, &p, time, json!({"findings":[]}));
        }
        report(&mut row, &p, time);
        if (2..10).contains(&n) {
            let v = view(&row);
            assert_eq!(v["items"][0]["status"], "exhausted");
            assert_eq!(v["items"][0]["probes"], 2);
        }
        if n >= 10 {
            assert_eq!(view(&row)["items"], json!([]));
        }
    }
    assert_eq!(row.attempts, 3 + 13 * 3 + 3);
}

#[test]
fn short_lifetime_and_expired_or_replaced_evidence_prevent_reuse() {
    let mut p = policy(false);
    let t = start();
    p.team.as_mut().unwrap().agenda = Some(Agenda {
        lifetime_cycles: 1,
        max_probes: 1,
        auto_start: false,
    });
    let mut row = proposed(&p, t);
    next(&mut row, &p, t + 240, &Default::default());
    report(&mut row, &p, t + 240);
    assert_eq!(view(&row)["items"][0]["status"], "expired");

    let p = policy(true);
    let mut row = proposed(&p, t);
    let mut stale = restored(&row);
    next(&mut stale, &p, t + 3600, &Default::default());
    for _ in 0..2 {
        assert!(matches!(pending(&stale), Work::Verify { .. }));
        run(&mut stale, &p, t + 3600, json!({"findings":[]}));
    }
    report(&mut stale, &p, t + 3600);
    assert_eq!(stale.attempts, 8);
    run(
        &mut row,
        &p,
        t + 240,
        observe(vec![item("a", "Correction", "normal")]),
    );
    run(&mut row, &p, t + 240, observe(vec![]));
    run(
        &mut row,
        &p,
        t + 240,
        json!({"findings":[item("a","Correction","normal")]}),
    );
    report(&mut row, &p, t + 240);
    assert_eq!(view(&row)["items"][0]["status"], "invalidated");
}

#[test]
fn retained_receipts_require_a_matching_question_authorization_and_domain() {
    let p = policy(true);
    let t = start();
    let mut row = proposed(&p, t);
    next(&mut row, &p, t + 240, &Default::default());
    run(&mut row, &p, t + 240, json!({"findings":[]}));
    report(&mut row, &p, t + 240);
    next(&mut row, &p, t + 480, &Default::default());
    for (path, bad) in [
        (
            "/1/agenda/opened/0/request/question",
            json!("Changed intent?"),
        ),
        ("/1/agenda/decisions", json!({})),
        ("/0/exploration/domain", json!("beta")),
        ("/0/exploration/issue", json!("a".repeat(64))),
        ("/1/agenda/opened/0/anchors/0/key", json!("b")),
        ("/0/agenda", Value::Null),
    ] {
        let mut value = json!(&row);
        *value["team"]["archive"]["cycles"]
            .pointer_mut(path)
            .unwrap() = bad;
        assert!(
            Record::parse("schedule:v1:research", &value.to_string()).is_err(),
            "{path}"
        );
    }
}

#[test]
fn approval_preview_checks_the_earliest_possible_claim_time() {
    let mut p = policy(true);
    p.team
        .as_mut()
        .unwrap()
        .patrol
        .as_mut()
        .unwrap()
        .recheck_after_secs = 30;
    let t = Timestamp::now().as_second() - now().as_second() - 1;
    let row = proposed(&p, t);
    let v = view(&row);
    assert_eq!(v["open"], true);
    assert_eq!(v["items"][0]["status"], "invalidated");
    assert!(v["items"][0].get("reference").is_none());
}

#[test]
fn owner_stop_survives_a_simultaneous_feedback_block() {
    use crate::schedules::signals::{Rating, Ratings};
    let mut p = policy(true);
    p.team
        .as_mut()
        .unwrap()
        .patrol
        .as_mut()
        .unwrap()
        .planning
        .as_mut()
        .unwrap()
        .learning = true;
    let t = start();
    let mut row = proposed(&p, t);
    next(&mut row, &p, t + 240, &Default::default());
    run(&mut row, &p, t + 240, json!({"findings":[]}));
    report(&mut row, &p, t + 240);
    let mut votes = vote(&row, AgendaAction::Stop);
    let mut ratings = Ratings::new();
    let feedback = row.learning_feedback(&mut ratings, None).unwrap();
    let reference = feedback["findings"][0]["reference"].as_str().unwrap();
    row.learning_feedback(&mut ratings, Some((reference, Rating::Irrelevant)))
        .unwrap();
    let preview = row.agenda_review(&mut votes, None, &ratings).unwrap();
    assert_eq!(preview["items"][0]["status"], "blocked");
    assert_eq!(preview["items"][0]["pending"], "stop");
    row.allocate(&p, at(t + 480), &Default::default(), &ratings, &votes, &[])
        .unwrap();
    let closed = view(&restored(&row));
    assert_eq!(closed["items"][0]["status"], "stopped");
}

#[test]
fn untried_questions_precede_retries_and_smaller_idle_budget_wins() {
    let t = start();
    for limit in [1, 2] {
        let mut p = policy(true);
        p.team
            .as_mut()
            .unwrap()
            .exploration
            .as_mut()
            .unwrap()
            .idle_cycles = limit;
        let mut row = Record::new(&p, now());
        let [a, b] = facts();
        let c = item("c", "Language option", "normal");
        for _ in 0..2 {
            run(
                &mut row,
                &p,
                t,
                observe(vec![a.clone(), b.clone(), c.clone()]),
            );
        }
        run(
            &mut row,
            &p,
            t,
            json!({"report":"ok","agenda":[
                {"question":"Cost of update?","keys":["a","b"]},
                {"question":"Cost of option?","keys":["b","c"]}
            ]}),
        );
        let mut prompts = vec![];
        for n in 1..=3 {
            let time = t + n * 240;
            next(&mut row, &p, time, &Default::default());
            if n <= 2 || limit == 2 {
                let task = run(&mut row, &p, time, json!({"findings":[]}));
                assert_ne!(
                    task.contains("Cost of update?"),
                    task.contains("Cost of option?")
                );
                prompts.push(task.contains("Cost of update?"));
            }
            report(&mut row, &p, time);
        }
        assert_ne!(prompts[0], prompts[1]);
        assert_eq!(view(&row)["probe_limit"], limit);
        if limit == 1 {
            assert!(
                view(&row)["items"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|i| i["status"] == "exhausted")
            );
        }
    }
}

#[test]
fn pending_questions_stay_within_the_owner_ballot_capacity() {
    let t = start();
    let p = policy(false);
    let mut row = Record::new(&p, now());
    for n in 0..5 {
        let time = t + n * 240;
        let keys = ["a", "b", "c"].map(|key| format!("{key}{n}"));
        let findings = keys
            .iter()
            .map(|k| item(k, &format!("claim {k}"), "normal"))
            .collect::<Vec<_>>();
        for _ in 0..2 {
            run(&mut row, &p, time, observe(findings.clone()));
        }
        run(
            &mut row,
            &p,
            time,
            json!({"report":"ok","agenda":[
                {"question":"Cost?","keys":[keys[0],keys[1]]},
                {"question":"Time?","keys":[keys[1],keys[2]]}
            ]}),
        );
    }
    let v = view(&row);
    let items = v["items"].as_array().unwrap();
    assert_eq!(items.len(), 8);
    assert_eq!(
        show(&row, &p)["team"]["cycles"][0]["agenda"]["dismissed"],
        2
    );
    let votes = items
        .iter()
        .map(|i| {
            (
                i["reference"].as_str().unwrap().to_owned(),
                AgendaAction::Reject,
            )
        })
        .collect();
    next(&mut row, &p, t + 1200, &votes);
    report(&mut row, &p, t + 1200);
    assert!(
        view(&row)["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|i| i["status"] == "rejected")
    );
}

#[test]
fn an_approved_issue_cannot_spend_the_reserved_report_or_verification_slot() {
    let mut p = policy(true);
    p.max_runs = Some(7);
    let t = start();
    let mut row = proposed(&p, t);
    next(&mut row, &p, t + 240, &Default::default());
    report(&mut row, &p, t + 240);
    assert_eq!(row.attempts, 6);
    assert!(row.next_due.is_none());
    assert_eq!(view(&row)["open"], false);
    assert_eq!(view(&row)["items"][0]["probes"], 0);
}

#[tokio::test]
async fn a_fresh_selected_seed_cannot_extend_the_older_anchor_while_queued() {
    let p = policy(true);
    let t = start();
    let [a, b] = facts();
    let mut row = Record::new(&p, now());
    run(&mut row, &p, t - 800, observe(vec![a.clone(), b]));
    run(&mut row, &p, t, observe(vec![a]));
    ask(&mut row, &p, t);
    next(&mut row, &p, t + 240, &Default::default());
    let (_, work) = row.claim_team(&p, at(t + 240)).unwrap();
    let guard = work.evidence.unwrap();
    let schedules::EvidenceGuard::Exploration(seed, oldest) = guard.as_ref() else {
        panic!("expected an investigation")
    };
    assert!(seed.valid(p.team.as_ref().unwrap(), Timestamp::now()));
    assert_eq!(*oldest, Some(at(t - 800)));
    let dir = tempfile::tempdir().unwrap();
    let db = PersistenceHandle::spawn(dir.path().join("queued.db"), None);
    let config = Arc::new(RwLock::new(Config::default()));
    assert!(!guard.current(&config, &db, &p).await);
}
