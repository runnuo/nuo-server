//! Each pass through Release Watch belongs to one durable attempt. Count
//! real requests as well as settled charges so replay cannot go unnoticed.
use super::{inspect, install_lab_pricing, seed_with_model, streamed, wait_for};
use crate::{
    server_binary, start, stop,
    support::{Cli, MockProvider, Result, Sandbox, binary_path},
};
use serde_json::{Value, json};
use std::{path::PathBuf, time::Duration};

mod decisions;
mod limits;

const PLAN: &str = "watch-example";
const FIRST: &str = "Baseline check";
const SECOND: &str = "Follow-up check";

struct Watch {
    sandbox: Sandbox,
    bin: PathBuf,
    mock: MockProvider,
    session: String,
    digest: String,
    prior_requests: usize,
}

impl Watch {
    fn new(wait_secs: u32, budget: u64) -> Result<Self> {
        let sandbox = Sandbox::new()?;
        let bin = binary_path()?;
        let mock = MockProvider::with_response("Seed session")?;
        install_lab_pricing(&sandbox, &mock.base_url())?;
        let session = seed_with_model(&sandbox, &mock, &bin, "lab/mock-1")?;
        let prior_requests = streamed(&mock).len();
        mock.set_stream_router(|body| {
            let answer = if body.contains(FIRST) {
                "amber"
            } else if body.contains(SECOND) {
                "green"
            } else {
                return None;
            };
            Some(json!({"role":"assistant","content":answer}))
        });
        let package = PathBuf::from(std::env::var("NUO_TEST_AUTONOMY_EXT")?);
        let verified = Cli::new(&server_binary(), &sandbox)
            .args(["plugin", "verify"])
            .arg(&package)
            .arg("--cases")
            .arg(package.join("cases.json"))
            .success()?;
        let verification: Value = serde_json::from_slice(&verified.stdout)?;
        assert_eq!(verification["ok"], true, "{verification}");
        let installed = Cli::new(&server_binary(), &sandbox)
            .args(["app", "install"])
            .arg(&package)
            .success()?;
        let metadata: Value = serde_json::from_slice(&installed.stdout)?;
        let digest = metadata["sha256"]
            .as_str()
            .ok_or("missing workflow digest")?;
        assert_eq!(verification["package"]["digest"], digest);
        sandbox.write_file(
            &sandbox.config_dir().join("server.toml"),
            format!(
                r#"
[collaboration]
spawn=["explore"]
[[schedules]]
id="{PLAN}"
session="{session}"
role="explore"
prompt="the staging release"
every_secs=60
max_runs=1
[schedules.app]
id="release-watch"
sha256="{digest}"
state_version=1
max_tasks=2
human_wait_secs={wait_secs}
cycle_timeout_secs=120
max_cost_nano_usd={budget}
"#
            ),
        )?;
        Ok(Self {
            sandbox,
            bin,
            mock,
            session,
            digest: digest.to_owned(),
            prior_requests,
        })
    }

    fn manage(&self) -> Cli<'_> {
        Cli::new(&self.bin, &self.sandbox)
            .args(["action", "--manage", PLAN, "--json"])
            .timeout(Duration::from_secs(10))
    }

    fn check_requests(&self, count: usize) {
        let calls = streamed(&self.mock).split_off(self.prior_requests);
        assert_eq!(calls.len(), count);
        for (i, call) in calls.iter().enumerate() {
            let messages = call["messages"].to_string();
            assert!(messages.contains([FIRST, SECOND][i]), "{messages}");
            assert!(!messages.contains([SECOND, FIRST][i]), "{messages}");
            assert!(messages.contains("the staging release"));
        }
    }

    fn check_settled(&self, row: &Value, count: usize) {
        assert_eq!(row["attempts"], 1, "{row}");
        assert_eq!(row["session"], self.session);
        let app = &row["app"];
        assert_eq!(app["revision"], self.digest);
        assert_eq!(app["tasks"], count);
        assert_eq!(app["requests"], count);
        assert_eq!(app["tokens"], count * 6);
        assert_eq!(app["cost_nano_usd"], count * 14);
        assert_eq!(app["incomplete"], false);
        let charges = app["charges"].as_array().unwrap();
        assert_eq!(charges.len(), count);
        for (i, charge) in charges.iter().enumerate() {
            assert_eq!(charge["role"], "explore");
            assert_eq!(charge["cycle"], 1);
            assert_eq!(charge["task"], i + 1);
            assert_eq!(charge["outcome"], "succeeded");
            assert_eq!(charge["cost_nano_usd"], 14);
        }
        self.check_requests(count);
    }

    fn question(&self, step: usize) -> Result<Value> {
        let row = wait_for(&self.sandbox, PLAN, |r| {
            r["last_outcome"].is_string()
                || (r["app"]["wait"].is_object() && r["app"]["tasks"] == step)
        })?;
        assert_eq!(row["state"], "waiting", "{row}");
        assert_eq!(row["history"], json!([]));
        assert!(row["app"]["state"].is_null());
        self.check_settled(&row, step);
        let view: Value = serde_json::from_slice(&self.manage().success()?.stdout)?;
        let wait = &view["wait"];
        assert_eq!(*wait, row["app"]["wait"]);
        assert!(row["app"].get("suspension").is_none());
        assert!(wait["id"].is_string());
        let (header, yes, no) = if step == 1 {
            ("Baseline review", "Recheck", "Stop")
        } else {
            ("Final review", "Keep", "Discard")
        };
        assert_eq!(wait["header"], header);
        assert_eq!(wait["options"][0]["label"], yes);
        assert_eq!(wait["options"][1]["label"], no);
        let prompt = wait["prompt"].as_str().ok_or("missing prompt")?;
        assert!(prompt.contains("amber"));
        assert_eq!(prompt.contains("green"), step == 2);
        Ok(wait.clone())
    }

    fn request_follow_up(&self) -> Result<Value> {
        let first = self.question(1)?;
        let token = self.preview(&first, "Recheck")?;
        self.answer(&first, "Recheck", &token)?;
        self.question(2)
    }

    fn command(&self, wait: &Value, choice: &str) -> Cli<'_> {
        self.manage()
            .args(["answer", "--set"])
            .arg(format!("wait={}", wait["id"].as_str().unwrap()))
            .arg("--set")
            .arg(format!("choice={choice}"))
    }

    fn preview(&self, wait: &Value, choice: &str) -> Result<String> {
        let out = self.command(wait, choice).success()?;
        let view: Value = serde_json::from_slice(&out.stdout)?;
        assert_eq!(view["applied"], false);
        assert_eq!(view["wait"], *wait);
        Ok(view["confirm"]
            .as_str()
            .ok_or("missing confirmation")?
            .to_owned())
    }

    fn answer(&self, wait: &Value, choice: &str, token: &str) -> Result<()> {
        let out = self
            .command(wait, choice)
            .args(["--apply", token])
            .success()?;
        let reply: Value = serde_json::from_slice(&out.stdout)?;
        assert_eq!(reply["applied"], true, "{reply}");
        Ok(())
    }

    fn reject(&self, wait: &Value, choice: &str, token: &str) -> Result<()> {
        let out = self
            .command(wait, choice)
            .args(["--apply", token])
            .output()?;
        assert!(!out.status.success(), "accepted stale {choice} for {wait}");
        Ok(())
    }

    fn finish(&self, outcome: &str, tasks: usize) -> Result<Value> {
        // A revoked plan is blocked even after its last claim has settled.
        let row = wait_for(&self.sandbox, PLAN, |r| r["last_outcome"].is_string())?;
        assert_eq!(row["last_outcome"], outcome, "{row}");
        assert!(row["active"].is_null() && row["app"]["wait"].is_null());
        assert_eq!(row["history"].as_array().unwrap().len(), 1);
        assert_eq!(row["history"][0]["outcome"], outcome);
        self.check_settled(&row, tasks);
        Ok(row)
    }
}

#[test]
#[ignore = "requires NUO_TEST_AUTONOMY_EXT"]
fn installed_watch_recovers_two_reviews_in_one_metered_attempt() -> Result<()> {
    let _serial = crate::support::serial();
    let watch = Watch::new(300, 28)?;
    let daemon = start(&watch.sandbox, &watch.bin)?;
    let first = watch.question(1)?;
    let token = watch.preview(&first, "Recheck")?;
    let initial = inspect(&watch.sandbox, &["show", PLAN])?;
    drop(daemon);

    let daemon = start(&watch.sandbox, &watch.bin)?;
    assert_eq!(watch.question(1)?, first);
    watch.reject(&first, "Stop", &token)?;
    watch.answer(&first, "Recheck", &token)?;
    let second = watch.question(2)?;
    assert_ne!(first["id"], second["id"]);
    // The five-minute wait on each question is capped by the same
    // two-minute cycle deadline, including time spent offline.
    assert_eq!(first["expires_at"], second["expires_at"]);
    let started: jiff::Timestamp = serde_json::from_value(initial["active"]["started"].clone())?;
    let deadline: jiff::Timestamp = serde_json::from_value(second["expires_at"].clone())?;
    assert_eq!(deadline, started.checked_add(Duration::from_secs(120))?);
    let pending = inspect(&watch.sandbox, &["show", PLAN])?;
    assert_eq!(pending["active"], initial["active"]);
    assert_eq!(pending["app"]["charges"][0], initial["app"]["charges"][0]);
    drop(daemon);

    let daemon = start(&watch.sandbox, &watch.bin)?;
    assert_eq!(watch.question(2)?, second);
    watch.reject(&first, "Recheck", &token)?;
    watch.reject(&second, "Keep", &token)?;
    let keep = watch.preview(&second, "Keep")?;
    watch.reject(&second, "Discard", &keep)?;
    watch.answer(&second, "Keep", &keep)?;
    // Kill immediately after acknowledgement, before relying on a commit.
    drop(daemon);
    let daemon = start(&watch.sandbox, &watch.bin)?;
    let row = watch.finish("succeeded", 2)?;
    assert_eq!(row["history"][0]["detail"], "Release checks retained");
    assert_eq!(
        row["app"]["state"],
        json!({"baseline":"amber","follow_up":"green"})
    );
    assert_eq!(row["app"]["charges"], pending["app"]["charges"]);
    watch.reject(&second, "Keep", &keep)?;
    stop(daemon);
    Ok(())
}

#[test]
#[ignore = "requires NUO_TEST_AUTONOMY_EXT"]
fn interrupted_follow_up_is_never_dispatched_again() -> Result<()> {
    let _serial = crate::support::serial();
    let watch = Watch::new(300, 28)?;
    let daemon = start(&watch.sandbox, &watch.bin)?;
    let first = watch.question(1)?;
    let pending = watch.mock.hold_request(SECOND);
    let token = watch.preview(&first, "Recheck")?;
    watch.answer(&first, "Recheck", &token)?;
    let held = pending.recv_timeout(Duration::from_secs(15))?;
    let row = inspect(&watch.sandbox, &["show", PLAN])?;
    assert_eq!(row["app"]["tasks"], 2);
    assert_eq!(row["app"]["charges"][1]["incomplete"], true);
    assert!(row["app"]["wait"].is_null());
    drop(daemon);
    drop(held);

    let daemon = start(&watch.sandbox, &watch.bin)?;
    let recovered = wait_for(&watch.sandbox, PLAN, |r| r["last_outcome"].is_string())?;
    assert_eq!(recovered["last_outcome"], "interrupted", "{recovered}");
    assert_eq!(recovered["attempts"], 1);
    assert_eq!(recovered["history"].as_array().unwrap().len(), 1);
    let app = &recovered["app"];
    assert!(app["state"].is_null() && app["pending"].is_null() && app["wait"].is_null());
    assert_eq!(app["tasks"], 2);
    assert_eq!(app["requests"], 1);
    assert_eq!(app["cost_nano_usd"], 14);
    assert_eq!(app["incomplete"], true);
    assert_eq!(app["charges"][0], row["app"]["charges"][0]);
    assert_eq!(app["charges"][1]["outcome"], "interrupted");
    assert_eq!(app["charges"][1]["incomplete"], true);
    watch.reject(&first, "Recheck", &token)?;
    watch.check_requests(2);
    stop(daemon);
    Ok(())
}
