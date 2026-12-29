//! Run the same campaign with opposite provider completion orders. Only
//! one copy crosses the SQLite boundary. Both must agree after every cycle.
use super::{patrol::at, planning::adaptive, *};
use crate::schedules::signals::{Vote, Votes};
use nuo_persistence::config::Governance;

const CYCLES: u32 = 40;
const ADD: u32 = 3;
const REVOKE: u32 = 23;
const ATTEMPTS: u32 = 5 * CYCLES + (REVOKE - ADD);

fn campaign() -> Schedule {
    let mut p = adaptive(ATTEMPTS);
    let team = p.team.as_mut().unwrap();
    team.patrol.as_mut().unwrap().runs_per_cycle = 6;
    team.governance = Some(Governance {
        candidates: vec![Scout {
            domain: "gamma".into(),
            role: "explore".into(),
        }],
        auto_add: vec![],
    });
    p.validate().unwrap();
    p
}

fn settle(row: &mut Record, index: usize, t: Timestamp, answer: Value) {
    row.finish_team(
        index,
        t,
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
    let result = row.team.as_ref().unwrap().turns[index]
        .settled
        .as_ref()
        .unwrap();
    assert_eq!(result.outcome, Outcome::Succeeded, "{:?}", result.error);
}

fn cycle(row: &mut Record, plan: &Schedule, n: u32, t: Timestamp, votes: &Votes, reverse: bool) {
    let shared = item("shared", "SHARED_RELEASE", "high");
    let supported = item("disputed", "SUPPORTED_CLAIM", "normal");
    let mut responses = vec![];
    let domains = if (ADD..REVOKE).contains(&n) { 3 } else { 2 };
    for domain in ["alpha", "beta", "gamma"].into_iter().take(domains) {
        let (index, req) = row.claim_with_votes(plan, t, votes).unwrap();
        assert_eq!(
            row.team.as_ref().unwrap().turns[index].work.domain(),
            Some(domain)
        );
        assert!(!req.prompt.contains("PRIVATE_REPORT"));
        let mut findings = vec![shared.clone()];
        if domain != "gamma" {
            findings.push(if domain == "alpha" {
                supported.clone()
            } else {
                let mut other = item("disputed", "OPPOSING_CLAIM", "normal");
                other["url"] = json!("https://beta.example.net/disputed");
                other
            });
            // Two distinct fresh findings per cycle eventually evict old facts.
            if n > 1 {
                findings.push(item(&format!("news-{n}-{domain}"), "New release", "high"));
            }
        }
        responses.push((
            index,
            json!({
                "findings":findings,
                "leads":[{"domain":"beta","key":"shared"}]
            }),
        ));
    }
    assert!(row.claim_team(plan, t).is_err());
    if reverse {
        responses.reverse();
    }
    for (index, answer) in responses {
        settle(row, index, t, answer);
    }

    assert_eq!(
        pending(row),
        Work::Verify {
            key: "disputed".into()
        }
    );
    let (index, review) = row.claim_team(plan, t).unwrap();
    assert_eq!(review.role, "skill");
    assert!(review.prompt.contains("OPPOSING_CLAIM"));
    assert!(review.prompt.contains("SUPPORTED_CLAIM"));
    assert!(review.prompt.contains("https://beta.example.net/disputed"));
    assert!(review.prompt.contains("https://example.org/disputed"));
    assert!(!review.prompt.contains("SHARED_RELEASE"));
    settle(row, index, t, json!({"findings":[supported]}));

    // The same lead nominated by every scout gets one check. At expiry
    // independent verification supersedes the ordinary follow-up.
    let (index, check) = row.claim_team(plan, t).unwrap();
    assert_eq!(check.prompt.matches("SHARED_RELEASE").count(), 1);
    assert!(!check.prompt.contains("OPPOSING_CLAIM"));
    if n == 1 {
        assert_eq!(check.role, "skill");
        settle(row, index, t, json!({"findings":[shared]}));
    } else {
        assert_eq!(check.role, "explore");
        settle(row, index, t, json!({"findings":[]}));
    }
    assert_eq!(pending(row), Work::Synthesize);
    let (index, _) = row.claim_team(plan, t).unwrap();
    let proposals = if n + 1 == ADD {
        json!([{"action":"add","domain":"gamma","key":"shared","rationale":"Check compatibility"}])
    } else {
        json!([])
    };
    settle(
        row,
        index,
        t,
        json!({"report":"PRIVATE_REPORT","proposals":proposals}),
    );
}

#[tokio::test]
async fn forty_cycles_recover_identically_across_roster_changes_and_history_eviction() {
    let dir = tempfile::tempdir().unwrap();
    let db = PersistenceHandle::spawn(dir.path().join("patrol.db"), None);
    let p = campaign();
    let mut live = Cursor::load(&db, &p).await.unwrap();
    let mut reference = Record::new(&p, now());
    let mut votes = Votes::new();
    let mut approval = String::new();
    let mut attempts = 0;
    for n in 0..CYCLES {
        // Wake late once, precisely at the verification boundary. No missed
        // slots are replayed. Subsequent deadlines follow settlement time.
        let t = if n == 1 {
            at(3600)
        } else {
            live.record.next_due.unwrap()
        };
        cycle(&mut live.record, &p, n, t, &votes, true);
        cycle(&mut reference, &p, n, t, &votes, false);
        live.commit(&db).await.unwrap();
        ledger::recover(&db).await.unwrap();
        live = Cursor::load(&db, &p).await.unwrap();
        let row = &live.record;
        assert!(
            json!(row) == json!(&reference),
            "replay diverged during cycle {n}"
        );
        attempts += if (ADD..REVOKE).contains(&n) { 6 } else { 5 };
        assert_eq!(row.attempts, attempts);
        assert_eq!(row.alerts.len(), ((n + 1) as usize).min(10));
        assert_eq!(row.alerts[0].findings.len(), if n == 1 { 0 } else { 2 });
        if n + 1 < CYCLES {
            let interval = if n == 1 { 240 } else { 60 };
            assert_eq!(row.next_due.unwrap().as_second(), t.as_second() + interval);
            assert!(live.record.claim_team(&p, t).is_err());
        }

        votes.clear();
        if n + 1 == ADD {
            let view = live
                .record
                .governance_review_at(&mut votes, None, t)
                .unwrap();
            approval = view["proposals"][0]["id"].as_str().unwrap().to_owned();
            live.record
                .governance_review_at(&mut votes, Some((Vote::Approve, &approval)), t)
                .unwrap();
        } else if n + 1 == REVOKE {
            // The originating proposal has already left the ten-cycle log.
            assert!(live.record.completion(u64::from(ADD * 5)).is_none());
            live.record
                .governance_review_at(&mut votes, Some((Vote::Revoke, &approval)), t)
                .unwrap();
        }
    }
    let row = &live.record;
    assert!(row.finished(&p));
    assert_eq!(row.attempts, u64::from(ATTEMPTS));
    let view = show(row, &p);
    let team = &view["team"];
    assert_eq!(team["remaining"], 0);
    assert_eq!(team["cycles_completed"], CYCLES);
    assert_eq!(team["cycles"].as_array().unwrap().len(), 10);
    assert_eq!(team["cycles"][9]["number"], CYCLES - 9);
    for cycle in team["cycles"].as_array().unwrap() {
        let sources = &cycle["sources"];
        assert_eq!(sources["observations"], 6);
        assert_eq!(sources["matching"], 5);
        assert_eq!(sources["dissenting"], 1);
        assert_eq!(sources["repeated_urls"], 1);
        assert_eq!(sources["multi_host_keys"], 0);
    }
    assert_eq!(team["knowledge"].as_object().unwrap().len(), 64);
    assert!(team["knowledge"]["news-2-alpha"].is_null());
    assert_eq!(team["knowledge"]["shared"]["verified_at"], json!(at(3600)));
    let sources = &team["sources"];
    assert_eq!(sources["shared"]["diversity"], "same_url");
    assert_eq!(sources["shared"]["repeated_urls"], 1);
    assert_eq!(sources["disputed"]["review"], "resolved");
    assert_eq!(sources["disputed"]["rejected_domains"], 1);
    assert_eq!(sources["disputed"]["distinct_hosts"], 1);
    assert_eq!(
        team["usage"],
        json!({
            "requests":ATTEMPTS, "tokens":8*ATTEMPTS, "cost_nano_usd":2*ATTEMPTS, "incomplete":false
        })
    );
    let quality = &team["governance"]["lifetime_quality"];
    assert_eq!(quality["alpha"]["surveys"], CYCLES);
    assert_eq!(quality["beta"]["contradicted"], CYCLES);
    assert_eq!(quality["gamma"]["surveys"], REVOKE - ADD);
    assert_eq!(team["planning"]["quality"]["alpha"]["surveys"], 10);
    assert_eq!(team["governance"]["active"].as_array().unwrap().len(), 2);
}
