//! The WASM guest first spends its only task on a draft. It can retain that
//! exact draft only after receiving the owner's response to its question.
use super::super::{streamed, wait_for};
use super::{
    ANSWER, Cli, MockProvider, Result, Sandbox, Value, binary_path, inspect, json, seed_parent,
    server_binary, start, stop, wait_success,
};
use std::path::PathBuf;
use std::time::Duration;

struct Review {
    bin: PathBuf,
    sandbox: Sandbox,
    mock: MockProvider,
    prior_requests: usize,
}

impl Review {
    fn new(wait_secs: Option<u32>) -> Result<Self> {
        let mock = MockProvider::with_response(ANSWER)?;
        let sandbox = Sandbox::new()?;
        let bin = binary_path()?;
        let session = seed_parent(&sandbox, &mock, &bin)?;
        let package = PathBuf::from(std::env::var("NUO_TEST_HUMAN_REVIEW_EXT")?);
        let verified = Cli::new(&server_binary(), &sandbox)
            .args(["plugin", "verify"])
            .arg(&package)
            .arg("--cases")
            .arg(package.join("cases.json"))
            .success()?;
        let verification: Value = serde_json::from_slice(&verified.stdout)?;
        assert_eq!(verification["ok"], true, "{verification}");
        let output = Cli::new(&server_binary(), &sandbox)
            .args(["app", "install"])
            .arg(&package)
            .success()?;
        let metadata: Value = serde_json::from_slice(&output.stdout)?;
        let digest = metadata["sha256"].as_str().ok_or("missing guest digest")?;
        assert_eq!(verification["package"]["digest"], digest);
        let wait_policy = wait_secs
            .map(|n| format!("human_wait_secs={n}"))
            .unwrap_or_default();
        sandbox.write_file(
            &sandbox.config_dir().join("server.toml"),
            format!(
                r#"
[collaboration]
spawn=["explore"]
[[schedules]]
id="draft"
session="{session}"
agent="explore"
prompt="the latest release"
every_secs=60
max_runs=1
[schedules.app]
id="human-review"
sha256="{digest}"
state_version=1
max_tasks=1
{wait_policy}
"#
            ),
        )?;
        Ok(Self {
            bin,
            sandbox,
            prior_requests: streamed(&mock).len(),
            mock,
        })
    }

    fn command(&self, args: &[&str]) -> Cli<'_> {
        Cli::new(&self.bin, &self.sandbox)
            .args(["action", "--manage", "draft"])
            .args(args.iter().copied())
            .arg("--json")
            .timeout(Duration::from_secs(10))
    }

    fn manage(&self, args: &[&str]) -> Result<Value> {
        Ok(serde_json::from_slice(
            &self.command(args).success()?.stdout,
        )?)
    }

    fn question(&self) -> Result<Value> {
        let row = wait_for(&self.sandbox, "draft", |r| {
            r["last_outcome"].is_string() || (r["attempts"] == 1 && r["state"] == "waiting")
        })?;
        assert_eq!(row["history"], json!([]), "{row}");
        self.assert_one_task(&row);
        let view = self.manage(&[])?;
        let wait = &view["wait"];
        assert!(wait["id"].is_string(), "{view}");
        assert!(
            wait["prompt"].as_str().is_some_and(|s| s.contains(ANSWER)),
            "{view}"
        );
        assert_eq!(wait["options"][0]["label"], "Keep");
        assert_eq!(wait["options"][1]["label"], "Discard");
        Ok(wait.clone())
    }

    fn assert_one_task(&self, row: &Value) {
        assert_eq!(row["attempts"], 1, "{row}");
        assert_eq!(row["app"]["tasks"], 1, "{row}");
        assert_eq!(row["app"]["requests"], 1, "{row}");
        assert_eq!(streamed(&self.mock).len(), self.prior_requests + 1);
    }
}

#[test]
#[ignore = "requires NUO_TEST_HUMAN_REVIEW_EXT"]
fn human_wait_survives_restart_without_replaying_prior_work() -> Result<()> {
    let _serial = crate::support::serial();
    let review = Review::new(Some(300))?;
    let daemon = start(&review.sandbox, &review.bin)?;
    let question = review.question()?;
    // ChildGuard kills and reaps the child without giving it a chance to
    // flush an in-memory question as part of graceful shutdown.
    drop(daemon);

    let daemon = start(&review.sandbox, &review.bin)?;
    assert_eq!(review.question()?, question);
    let wait = format!("wait={}", question["id"].as_str().unwrap());
    let answer = ["answer", "--set", &wait, "--set", "choice=Keep"];
    let preview = review.manage(&answer)?;
    let token = preview["confirm"].as_str().ok_or("no confirmation token")?;
    assert_eq!(preview["applied"], false);
    for args in [
        ["answer", "--set", &wait, "--set", "choice=Discard"],
        ["answer", "--set", "wait=stale", "--set", "choice=Keep"],
    ] {
        let rejected = review.command(&args).args(["--apply", token]).output()?;
        assert!(!rejected.status.success());
    }
    assert_eq!(review.question()?, question);
    let apply = || review.command(&answer).args(["--apply", token]);
    let reply: Value = serde_json::from_slice(&apply().success()?.stdout)?;
    assert_eq!(reply["applied"], true, "{reply}");
    // Lose the process immediately after acknowledgement. Recovery must
    // honor the recorded choice even if the worker has not observed it yet.
    drop(daemon);
    let daemon = start(&review.sandbox, &review.bin)?;
    assert!(!apply().output()?.status.success());
    let row = wait_success(&review.sandbox, "draft", "finished", 1)?;
    assert_eq!(row["app"]["state"], json!({"draft": ANSWER}));
    assert_eq!(row["history"].as_array().unwrap().len(), 1);
    assert!(review.manage(&[])?["wait"].is_null());
    review.assert_one_task(&row);
    stop(daemon);

    let daemon = start(&review.sandbox, &review.bin)?;
    assert!(!apply().output()?.status.success());
    let after = inspect(&review.sandbox, &["show", "draft"])?;
    assert_eq!(after["history"], row["history"]);
    review.assert_one_task(&after);
    stop(daemon);
    Ok(())
}

#[test]
#[ignore = "requires NUO_TEST_HUMAN_REVIEW_EXT"]
fn cancelled_expired_and_unattended_waits_never_resume() -> Result<()> {
    let _serial = crate::support::serial();
    for (seconds, expected) in [
        (Some(300), "cancelled"),
        (Some(1), "timed_out"),
        (None, "failed"),
    ] {
        let review = Review::new(seconds)?;
        let daemon = start(&review.sandbox, &review.bin)?;
        if expected == "cancelled" {
            let question = review.question()?;
            let wait = format!("wait={}", question["id"].as_str().unwrap());
            let answer = ["answer", "--set", &wait, "--set", "choice=Keep"];
            let preview = review.manage(&answer)?;
            let cancel = review.manage(&["cancel-wait", "--set", &wait])?;
            let confirmed = review.manage(&[
                "cancel-wait",
                "--set",
                &wait,
                "--apply",
                cancel["confirm"].as_str().unwrap(),
            ])?;
            assert_eq!(confirmed["applied"], true);
            let stale = review
                .command(&answer)
                .args(["--apply", preview["confirm"].as_str().unwrap()])
                .output()?;
            assert!(!stale.status.success());
        }
        let row = wait_for(&review.sandbox, "draft", |r| r["state"] == "finished")?;
        assert_eq!(row["last_outcome"], expected, "{row}");
        assert!(row["app"]["state"].is_null(), "{row}");
        assert!(review.manage(&[])?["wait"].is_null());
        review.assert_one_task(&row);
        stop(daemon);
    }
    Ok(())
}

#[test]
#[ignore = "requires NUO_TEST_HUMAN_REVIEW_EXT"]
fn restoring_a_revoked_grant_cannot_revive_a_wait() -> Result<()> {
    let _serial = crate::support::serial();
    let review = Review::new(Some(300))?;
    let daemon = start(&review.sandbox, &review.bin)?;
    let question = review.question()?;
    let wait = format!("wait={}", question["id"].as_str().unwrap());
    let answer = ["answer", "--set", &wait, "--set", "choice=Keep"];
    let preview = review.manage(&answer)?;
    let token = preview["confirm"].as_str().unwrap();
    stop(daemon);

    let config = review.sandbox.config_dir().join("server.toml");
    let original = std::fs::read_to_string(&config)?;
    let revoked = original.replace(r#"spawn=["explore"]"#, "spawn=[]");
    assert_ne!(original, revoked);
    review.sandbox.write_file(&config, revoked)?;
    let daemon = start(&review.sandbox, &review.bin)?;
    let row = wait_for(&review.sandbox, "draft", |r| r["last_outcome"].is_string())?;
    assert_eq!(row["last_outcome"], "cancelled", "{row}");
    assert!(review.manage(&[])?["wait"].is_null());
    stop(daemon);

    review.sandbox.write_file(&config, original)?;
    let daemon = start(&review.sandbox, &review.bin)?;
    let old = review.command(&answer).args(["--apply", token]).output()?;
    assert!(!old.status.success());
    let restored = inspect(&review.sandbox, &["show", "draft"])?;
    assert_eq!(restored["history"], row["history"]);
    assert!(restored["app"]["state"].is_null());
    review.assert_one_task(&restored);
    stop(daemon);
    Ok(())
}
