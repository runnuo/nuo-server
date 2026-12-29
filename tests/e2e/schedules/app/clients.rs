//! Hand off one installed draft's actual owner receipts to both client suites.
use super::super::{streamed, wait_for};
use super::*;
use std::{fs, path::PathBuf};

#[test]
#[ignore = "requires NUO_TEST_HUMAN_REVIEW_EXT and NUO_TEST_CLIENT_EVIDENCE"]
fn installed_draft_supplies_setup_answer_and_view_receipts() -> Result<()> {
    let _serial = crate::support::serial();
    let dir = PathBuf::from(std::env::var("NUO_TEST_CLIENT_EVIDENCE")?);
    let sandbox = Sandbox::new()?;
    let mock = MockProvider::with_response(ANSWER)?;
    let bin = binary_path()?;
    let session = seed_parent(&sandbox, &mock, &bin)?;
    let prior = streamed(&mock).len();
    let package = std::env::var("NUO_TEST_HUMAN_REVIEW_EXT")?;
    let installed = Cli::new(&server_binary(), &sandbox)
        .args(["app", "install", &package])
        .success()?;
    let metadata: Value = serde_json::from_slice(&installed.stdout)?;
    let digest = metadata["sha256"].as_str().ok_or("missing digest")?;
    let config = sandbox.config_dir().join("server.toml");
    let original = "[collaboration]\nspawn=[]\n";
    sandbox.write_file(&config, original)?;
    let daemon = start(&sandbox, &bin)?;
    let action = |args: &[&str]| {
        Cli::new(&bin, &sandbox)
            .arg("action")
            .args(args.iter().copied())
    };
    let receipt = |cmd: Cli<'_>| -> Result<Value> {
        Ok(serde_json::from_slice(
            &cmd.arg("--json").success()?.stdout,
        )?)
    };
    let display =
        |cmd: Cli<'_>| -> Result<String> { Ok(String::from_utf8(cmd.success()?.stdout)?) };

    let choices = receipt(action(&["--setup"]))?;
    let revision = choices
        .as_array()
        .and_then(|rows| rows.iter().find(|r| r["digest"] == digest))
        .ok_or("installed preset missing")?;
    assert_eq!(revision["manifest"]["id"], "human-review");
    let setup = |id: &str| {
        action(&[
            "--setup",
            digest,
            "draft",
            id,
            "--set",
            "plan.human_wait_secs=300",
        ])
    };
    let absent = "00000000-0000-4000-8000-000000000001";
    let missing = receipt(setup(absent))?;
    assert_eq!(missing["readiness"]["parent"], "missing");
    assert!(missing["confirm"].is_null());
    let blocked = display(setup(absent))?;
    assert!(blocked.contains("Parent thread missing") && !blocked.contains("--apply"));
    let ready = receipt(setup(&session))?;
    let create = ready["confirm"].as_str().ok_or("setup blocked")?;
    assert_eq!(ready["added_grants"], json!(["explore"]));
    let changed = setup(&session).args(["--prompt", "Different draft", "--apply", create]);
    assert!(!changed.output()?.status.success());
    assert_eq!(fs::read_to_string(&config)?, original);
    let apply = || setup(&session).args(["--apply", create]);
    let created = receipt(apply())?;
    assert_eq!(created["applied"], true);
    assert_eq!(created["plan"], ready["plan"]);
    assert!(created["confirm"].is_null());
    let saved = fs::read_to_string(&config)?;
    assert!(!apply().output()?.status.success());
    assert_eq!(fs::read_to_string(&config)?, saved);
    assert_eq!(streamed(&mock).len(), prior);

    action(&["draft", "run", "draft-1"]).success()?;
    let pending = wait_for(&sandbox, "draft", |r| {
        r["state"] == "waiting" || r["last_outcome"].is_string()
    })?;
    assert_eq!(pending["state"], "waiting", "{pending}");
    let manage = || action(&["--manage", "draft"]);
    let status = receipt(manage())?;
    let question = &status["wait"];
    assert!(
        question["prompt"]
            .as_str()
            .is_some_and(|p| p.contains(ANSWER))
    );
    let id = question["id"].as_str().ok_or("missing wait")?;
    let wait = format!("wait={id}");
    let answer = |id: &str, choice: &str| manage().args(["answer", "--set", id, "--set", choice]);
    let keep = || answer(&wait, "choice=Keep");
    let rendered = display(keep())?;
    assert!(rendered.contains(ANSWER));
    assert!(rendered.contains(&format!("Send \"Keep\" for wait {id}.")));
    assert!(rendered.contains("Further work may incur charges."));
    assert!(rendered.contains("Repeat with --apply"));
    let preview = receipt(keep())?;
    assert_eq!(preview["wait"], *question);
    assert_eq!(preview["applied"], false);
    let token = preview["confirm"].as_str().ok_or("answer blocked")?;
    for wrong in [
        answer("wait=stale", "choice=Keep"),
        answer(&wait, "choice=Discard"),
    ] {
        assert!(!wrong.args(["--apply", token]).output()?.status.success());
    }
    assert_eq!(receipt(manage())?["wait"], *question);
    let confirm = || keep().args(["--apply", token]);
    let applied = receipt(confirm())?;
    assert_eq!(applied["applied"], true);
    assert!(applied["confirm"].is_null() && applied["wait"].is_null());
    let row = wait_success(&sandbox, "draft", "finished", 1)?;
    assert_eq!(row["app"]["state"], json!({"draft": ANSWER}));
    assert!(!confirm().output()?.status.success());
    let after = receipt(manage())?;
    assert!(after["wait"].is_null());
    assert_eq!(after["history"].as_array().unwrap().len(), 1);

    let report = || action(&["draft", "report"]);
    let view = receipt(report())?;
    let text = display(report())?;
    assert!(text.contains("Draft retained"), "{text}");
    assert_eq!(text.trim_end(), view["fallback"]);
    let observed = inspect(&sandbox, &["show", "draft"])?;
    assert_eq!(observed["attempts"], 1);
    assert_eq!(observed["app"]["tasks"], 1);
    assert_eq!(observed["app"]["requests"], 1);
    assert_eq!(observed["history"], row["history"]);
    assert_eq!(streamed(&mock).len(), prior + 1);
    stop(daemon);

    let setup = json!({"revision":revision, "missing":missing, "ready":ready, "applied":created});
    let answer = json!({"status":status, "preview":preview, "applied":applied, "after":after});
    for (name, payload) in [("setup", setup), ("answer", answer), ("view", view)] {
        let out = fs::File::create_new(dir.join(format!("{name}.json")))?;
        serde_json::to_writer(out, &payload)?;
    }
    Ok(())
}
