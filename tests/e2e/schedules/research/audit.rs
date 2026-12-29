//! Real WASM guest, stdio article reader and owner CLI. The loopback model
//! extracts only the version it actually sees in the tool result.
use super::*;
use crate::support::ChildGuard;
use nuo_protocol::plugin::{
    management::ChangeReview,
    report::{EvidenceStatus, ReceiptStatus, WorkflowReport},
};

const FIRST: &str = "https://one.example/announcement";
const SECOND: &str = "https://two.example/migration";
const READER: &str = "SOURCE_REVIEW_READER";
const OLD: &str = "2.1.0";
const NEW: &str = "3.2.0";

#[derive(Clone, Copy)]
enum Mode {
    Read,
    RepeatOld,
    SkipRead,
    SwapUrl,
    InventReview,
}

fn answer(body: &str, mode: Mode) -> Option<Value> {
    let req: Value = serde_json::from_str(body).ok()?;
    let messages = &req["messages"];
    let text = messages.to_string();
    let reply = if text.contains(REVIEWER) {
        let quote = if matches!(mode, Mode::InventReview) {
            "FORGED_REVIEW"
        } else if text.contains(NEW) {
            NEW
        } else {
            OLD
        };
        json!({"quote":quote})
    } else if text.contains(READER) {
        let url = [FIRST, SECOND].into_iter().find(|url| text.contains(url))?;
        if matches!(mode, Mode::SkipRead) {
            let claim = json!({"url":url, "quote":OLD});
            return Some(json!({"role":"assistant","content":claim.to_string()}));
        }
        let Some(result) = messages.as_array()?.iter().find(|m| m["role"] == "tool") else {
            return Some(MockProvider::tool_delta("read_url", json!({"url":url})));
        };
        let content = result["content"].to_string();
        let read = [OLD, NEW].into_iter().find(|v| content.contains(v))?;
        let quote = if matches!(mode, Mode::RepeatOld) {
            OLD
        } else {
            read
        };
        let url = if matches!(mode, Mode::SwapUrl) {
            SECOND
        } else {
            url
        };
        json!({"url":url, "quote":quote})
    } else {
        return None;
    };
    Some(json!({"role":"assistant","content":reply.to_string()}))
}

fn setup() -> Result<(Fixture, ChildGuard)> {
    let f = Fixture::empty()?;
    let daemon = f.start()?;
    let session = seed_session(&f.sandbox, &f.bin)?;
    let versions = f.sandbox.home().join("versions.txt");
    f.sandbox.write_file(&versions, OLD)?;
    let web = reader::stage(
        &f.sandbox,
        &versions,
        FIRST,
        SECOND,
        "https://one.example/long",
    )?;
    plugin(&f, &["install", web.to_str().ok_or("web path")?])?;
    plugin(&f, &["approve", "tool", "web"])?;
    let (revision, inventory) = activate(
        &f,
        &[
            ("agents", "reader"),
            ("agents", "reviewer"),
            ("workflows", "source-audit"),
        ],
    )?;
    let workflow = inventory
        .bundles
        .iter()
        .find(|w| {
            w.manifest.origin.as_ref().is_some_and(|o| {
                o.extension == "source-review"
                    && o.member == "source-audit"
                    && o.revision == revision
            })
        })
        .ok_or("missing source audit workflow")?;
    let args = [
        "action",
        "--setup",
        &workflow.digest,
        "audit",
        &session,
        "--json",
    ];
    let preview: Value = serde_json::from_slice(&f.cli().args(args).success()?.stdout)?;
    let token = preview["confirm"]
        .as_str()
        .unwrap_or_else(|| panic!("setup: {preview}"));
    f.cli().args(args).args(["--apply", token]).success()?;
    Ok((f, daemon))
}

fn run(f: &Fixture, cycle: u64, mode: Mode) -> Result<WorkflowReport> {
    f.mock.set_stream_router(move |body| answer(body, mode));
    f.cli()
        .args(["action", "audit", "run", &format!("cycle-{cycle}")])
        .success()?;
    let row = wait_for(&f.sandbox, "audit", |r| {
        r["attempts"] == cycle && r["active"].is_null()
    })?;
    let history: ChangeReview = serde_json::from_slice(
        &f.cli()
            .args(["action", "--manage", "audit", "--json"])
            .success()?
            .stdout,
    )?;
    let latest = &history.history[0];
    assert_eq!(latest.attempt, cycle);
    let report = latest
        .structured
        .clone()
        .unwrap_or_else(|| panic!("missing report: {latest:?} {row}"));
    assert_eq!(report.cycle, cycle);
    assert_eq!(report.conclusions.len(), 1);
    assert_eq!(
        row["last_outcome"],
        if report.review_required {
            "failed"
        } else {
            "succeeded"
        }
    );
    Ok(report)
}

fn check_verified(report: &WorkflowReport, version: &str) {
    assert!(!report.review_required);
    let conclusion = &report.conclusions[0];
    assert_eq!(conclusion.status, EvidenceStatus::Verified);
    assert_eq!(conclusion.value.as_deref(), Some(version));
    assert_eq!(conclusion.evidence.len(), 2);
    for (record, (url, publisher)) in conclusion
        .evidence
        .iter()
        .zip([(FIRST, "one"), (SECOND, "two")])
    {
        assert_eq!(record.url, url);
        assert_eq!(record.publisher.as_deref(), Some(publisher));
        assert_eq!(record.receipt_status, ReceiptStatus::Confirmed);
        assert!(
            record
                .receipt_digest
                .as_ref()
                .is_some_and(|d| d.len() == 64)
        );
        assert!(record.observed_at > 0 && record.quote_verified);
        assert_eq!(record.quote.as_deref(), Some(version));
    }
    assert_ne!(
        conclusion.evidence[0].receipt_digest,
        conclusion.evidence[1].receipt_digest
    );
}

fn check_withheld(
    f: &Fixture,
    report: &WorkflowReport,
    status: EvidenceStatus,
    reason: &str,
) -> Result<()> {
    assert!(report.review_required);
    let conclusion = &report.conclusions[0];
    assert_eq!(conclusion.status, status);
    assert_eq!(conclusion.reason.as_deref(), Some(reason));
    assert!(conclusion.value.is_none());
    let cycle = report.cycle.to_string();
    let export = f
        .cli()
        .args([
            "action",
            "--export",
            "audit",
            "--format",
            "json",
            "--from",
            &cycle,
            "--to",
            &cycle,
            "--verified-only",
        ])
        .output()?;
    assert!(!export.status.success());
    assert!(export.stdout.is_empty());
    Ok(())
}

#[test]
#[ignore = "requires NUO_TEST_RESEARCH_EXT"]
fn verified_reads_keep_the_original_evidence_cycle_across_restart() -> Result<()> {
    let _serial = crate::support::serial();
    let (f, daemon) = setup()?;
    let first = run(&f, 1, Mode::Read)?;
    check_verified(&first, OLD);
    assert!(!first.deferred);
    assert_eq!(first.conclusions[0].evidence_cycle, 1);
    let calls = streamed(&f.mock);
    assert_eq!(calls.len(), 6);
    for call in &calls[1..5] {
        let text = call["messages"].to_string();
        assert!(text.contains(READER) && !text.contains(PARENT));
        assert_ne!(text.contains(FIRST), text.contains(SECOND));
    }
    let review = calls[5]["messages"].to_string();
    assert!(review.contains(REVIEWER) && review.contains(FIRST) && review.contains(SECOND));
    assert!(!review.contains(PARENT));
    assert!(calls[5]["tools"].is_null() || calls[5]["tools"] == json!([]));
    crate::stop(daemon);
    let daemon = f.start()?;
    let second = run(&f, 2, Mode::Read)?;
    check_verified(&second, OLD);
    assert!(second.deferred && !second.conclusions[0].changed);
    assert_eq!(second.conclusions[0].evidence_cycle, 1);
    assert_eq!(
        second.conclusions[0].evidence,
        first.conclusions[0].evidence
    );
    assert_eq!(streamed(&f.mock).len(), 6, "unchanged pages need no model");
    f.sandbox
        .write_file(&f.sandbox.home().join("versions.txt"), NEW)?;
    let third = run(&f, 3, Mode::Read)?;
    check_verified(&third, NEW);
    assert_eq!(third.conclusions[0].evidence_cycle, 3);
    assert!(!third.deferred && third.conclusions[0].changed);
    assert_eq!(streamed(&f.mock).len(), 11);
    let export: Value = serde_json::from_slice(
        &f.cli()
            .args([
                "action",
                "--export",
                "audit",
                "--format",
                "json",
                "--from",
                "1",
                "--to",
                "3",
                "--verified-only",
            ])
            .success()?
            .stdout,
    )?;
    assert_eq!(export["cycles"], json!([1, 2, 3]));
    assert!(!export.to_string().contains(PARENT));
    crate::stop(daemon);
    Ok(())
}

#[test]
#[ignore = "requires NUO_TEST_RESEARCH_EXT"]
fn changing_the_question_requires_fresh_readers_even_on_identical_pages() -> Result<()> {
    let _serial = crate::support::serial();
    let (f, daemon) = setup()?;
    check_verified(&run(&f, 1, Mode::Read)?, OLD);
    let change = |args: &[&str]| -> Result<()> {
        let request = || {
            f.cli()
                .args(["action", "--manage", "audit"])
                .args(args.iter().copied())
                .arg("--json")
        };
        let preview: Value = serde_json::from_slice(&request().success()?.stdout)?;
        let token = preview["confirm"].as_str().ok_or("missing review token")?;
        request().args(["--apply", token]).success()?;
        Ok(())
    };
    change(&["pause"])?;
    change(&[
        "edit",
        "--set",
        "plan.prompt=What format do the new migration notes specify? Quote the version.",
    ])?;
    change(&["resume"])?;
    let edited = run(&f, 2, Mode::Read)?;
    check_verified(&edited, OLD);
    assert!(!edited.deferred && edited.conclusions[0].changed);
    assert_eq!(edited.conclusions[0].evidence_cycle, 2);
    let calls = streamed(&f.mock);
    assert_eq!(calls.len(), 11);
    assert!(
        calls[6..]
            .iter()
            .all(|c| c["messages"].to_string().contains("new migration notes"))
    );
    crate::stop(daemon);
    Ok(())
}

#[test]
#[ignore = "requires NUO_TEST_RESEARCH_EXT"]
fn changed_articles_cannot_reuse_an_old_quote_as_new_evidence() -> Result<()> {
    let _serial = crate::support::serial();
    let (f, daemon) = setup()?;
    let first = run(&f, 1, Mode::Read)?;
    check_verified(&first, OLD);
    f.sandbox
        .write_file(&f.sandbox.home().join("versions.txt"), NEW)?;
    let second = run(&f, 2, Mode::RepeatOld)?;
    check_withheld(&f, &second, EvidenceStatus::Unverified, "unconfirmed_quote")?;
    assert!(!second.deferred && !serde_json::to_string(&second)?.contains(OLD));
    let calls = streamed(&f.mock);
    assert_eq!(calls.len(), 10);
    assert_eq!(
        calls[6..]
            .iter()
            .filter(|c| c["messages"].to_string().contains(NEW))
            .count(),
        2
    );
    crate::stop(daemon);
    Ok(())
}

#[test]
#[ignore = "requires NUO_TEST_RESEARCH_EXT"]
fn conflicting_quotes_remain_visible_but_outside_verified_exports() -> Result<()> {
    let _serial = crate::support::serial();
    let (f, daemon) = setup()?;
    f.sandbox.write_file(
        &f.sandbox.home().join("versions.txt"),
        format!("{OLD}\n{NEW}"),
    )?;
    let report = run(&f, 1, Mode::Read)?;
    check_withheld(&f, &report, EvidenceStatus::Conflict, "sources_disagree")?;
    let evidence = &report.conclusions[0].evidence;
    assert_eq!(evidence.len(), 2);
    assert_eq!(evidence[0].quote.as_deref(), Some(OLD));
    assert_eq!(evidence[1].quote.as_deref(), Some(NEW));
    assert!(evidence.iter().all(|e| e.quote_verified));
    assert_eq!(streamed(&f.mock).len(), 5);
    crate::stop(daemon);
    Ok(())
}

#[test]
#[ignore = "requires NUO_TEST_RESEARCH_EXT"]
fn wrong_source_or_rewritten_review_cannot_be_verified() -> Result<()> {
    let _serial = crate::support::serial();
    for (mode, reason, count) in [
        (Mode::SkipRead, "unconfirmed_quote", 3),
        (Mode::SwapUrl, "unconfirmed_quote", 5),
        (Mode::InventReview, "review_withheld", 6),
    ] {
        let (f, daemon) = setup()?;
        let report = run(&f, 1, mode)?;
        check_withheld(&f, &report, EvidenceStatus::Unverified, reason)?;
        assert!(!serde_json::to_string(&report)?.contains("FORGED_REVIEW"));
        assert_eq!(streamed(&f.mock).len(), count);
        crate::stop(daemon);
    }
    Ok(())
}
