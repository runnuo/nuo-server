//! Exercise the installed form guest through the same owner IPC as the CLI.
use super::super::{streamed, wait_for};
use super::{
    ANSWER, Cli, MockProvider, Result, Sandbox, Value, binary_path, json, seed_parent,
    server_binary, start, stop, wait_success,
};
use crate::support::ws::{connect_ws, next_json};
use futures::SinkExt;
use std::path::PathBuf;
use std::time::Duration;
use tokio_tungstenite::tungstenite::Message;

const PLAN: &str = "dispatch-example";

struct Dispatch {
    bin: PathBuf,
    sandbox: Sandbox,
    mock: MockProvider,
    prior_requests: usize,
}

impl Dispatch {
    fn launch(wait_secs: u32) -> Result<(Self, crate::support::ChildGuard)> {
        let mock = MockProvider::with_response(ANSWER)?;
        let sandbox = Sandbox::new()?;
        let bin = binary_path()?;
        let session = seed_parent(&sandbox, &mock, &bin)?;
        let package = PathBuf::from(std::env::var("NUO_TEST_APPLICATION_UI_EXT")?);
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
        let prior_requests = streamed(&mock).len();
        let daemon = start(&sandbox, &bin)?;
        let setup = || {
            Cli::new(&bin, &sandbox)
                .args([
                    "action", "--setup", digest, PLAN, &session, "--json", "--set",
                ])
                .arg(format!("plan.human_wait_secs={wait_secs}"))
        };
        let preview: Value = serde_json::from_slice(&setup().success()?.stdout)?;
        assert_eq!(preview["decision"], "await_form", "{preview}");
        assert_eq!(preview["trigger"], "run");
        let token = preview["confirm"].as_str().ok_or("setup not ready")?;
        let applied = setup().args(["--apply", token]).success()?;
        let plan: Value = serde_json::from_slice(&applied.stdout)?;
        assert_eq!(plan["applied"], true);
        assert_eq!(plan["plan"], preview["plan"]);
        Cli::new(&bin, &sandbox)
            .args(["action", PLAN, "run", "dispatch-1"])
            .success()?;
        Ok((
            Self {
                bin,
                sandbox,
                prior_requests,
                mock,
            },
            daemon,
        ))
    }

    fn command(&self, args: &[&str]) -> Cli<'_> {
        Cli::new(&self.bin, &self.sandbox)
            .args(["action", "--manage", PLAN])
            .args(args.iter().copied())
            .arg("--json")
            .timeout(Duration::from_secs(10))
    }

    fn manage(&self, args: &[&str]) -> Result<Value> {
        Ok(serde_json::from_slice(
            &self.command(args).success()?.stdout,
        )?)
    }

    fn assert_no_model_work(&self, row: &Value) {
        assert_eq!(row["attempts"], 1, "{row}");
        assert_eq!(row["app"]["tasks"], 0, "{row}");
        assert_eq!(row["app"]["requests"], 0, "{row}");
        assert_eq!(streamed(&self.mock).len(), self.prior_requests);
    }

    fn form(&self) -> Result<Value> {
        let row = wait_for(&self.sandbox, PLAN, |r| {
            r["last_outcome"].is_string() || (r["attempts"] == 1 && r["state"] == "waiting")
        })?;
        assert_eq!(row["history"], json!([]), "{row}");
        assert!(row["app"]["state"].is_null(), "{row}");
        self.assert_no_model_work(&row);
        let view = self.manage(&[])?;
        let wait = &view["wait"];
        assert!(wait["id"].is_string(), "{view}");
        assert_eq!(wait["header"], "Dispatch request");
        assert_eq!(
            wait["prompt"],
            "Enter dispatch details for the shared report."
        );
        assert_eq!(wait["options"], json!([]));
        assert_eq!(
            wait["fields"],
            json!([
                {"kind":"text","key":"team","label":"Team","max_bytes":64},
                {"kind":"integer","key":"units","label":"Units","min":1,"max":100},
                {"kind":"choice","key":"priority","label":"Priority","options":["Normal","Urgent"]}
            ])
        );
        Ok(wait.clone())
    }
}

fn submission(binding: &str) -> [&str; 9] {
    [
        "submit-form",
        "--set",
        binding,
        "--set",
        "field.team=Orchid",
        "--set",
        "field.units=3",
        "--set",
        "field.priority=Urgent",
    ]
}

async fn reject_remote_confirmation(sandbox: &Sandbox, preview: &Value) -> Result<()> {
    let mut ws = connect_ws(sandbox).await?;
    let mut request = preview["request"].clone();
    request["confirm"] = preview["confirm"].clone();
    let request = nuo_protocol::ControlRequest::ManageWorkflow {
        request: serde_json::from_value(request)?,
    };
    ws.send(Message::Text(
        json!({"type":"Control","request_id":37,"request":request})
            .to_string()
            .into(),
    ))
    .await?;
    loop {
        let reply = next_json(&mut ws).await?;
        if reply["type"] == "ControlReply" && reply["request_id"] == 37 {
            assert_eq!(reply["ok"], false, "{reply}");
            assert_eq!(reply["code"], "owner_ipc_required");
            assert!(reply["payload"].is_null());
            return Ok(());
        }
    }
}

#[tokio::test]
#[ignore = "requires NUO_TEST_APPLICATION_UI_EXT"]
async fn installed_dispatch_form_commits_only_the_reviewed_fields() -> Result<()> {
    let _serial = crate::support::serial();
    let (f, daemon) = Dispatch::launch(300)?;
    let form = f.form()?;
    drop(daemon);
    let daemon = start(&f.sandbox, &f.bin)?;
    assert_eq!(f.form()?, form);
    let id = form["id"].as_str().unwrap();
    let binding = format!("wait={id}");
    let submit = submission(&binding);

    // A malformed form must never produce a review token.
    for (index, value) in [
        (2, "wait=stale"),
        (4, "field.team=Orchid\nDispatch"),
        (6, "field.units=0"),
        (6, "field.units=101"),
        (6, "field.units=03"),
        (8, "field.priority=Unknown"),
    ] {
        let mut invalid = submit;
        invalid[index] = value;
        assert!(!f.command(&invalid).output()?.status.success(), "{value}");
    }
    assert!(!f.command(&submit[..7]).output()?.status.success());
    for extra in ["field.admin=true", "field.team=Other"] {
        let rejected = f.command(&submit).args(["--set", extra]).output()?;
        assert!(!rejected.status.success(), "{extra}");
    }
    let answer = ["answer", "--set", &binding, "--set", "choice=Urgent"];
    assert!(!f.command(&answer).output()?.status.success());
    let preview = f.manage(&submit)?;
    assert_eq!(preview["applied"], false);
    assert_eq!(preview["wait"], form);
    assert_eq!(preview["request"]["operation"], "submit_form");
    assert_eq!(
        preview["request"]["values"],
        json!({
            "wait":id, "field.team":"Orchid", "field.units":"3", "field.priority":"Urgent"
        })
    );
    let token = preview["confirm"].as_str().ok_or("missing review token")?;
    reject_remote_confirmation(&f.sandbox, &preview).await?;

    // Each of these edits would be valid in its own preview.
    for (index, value) in [
        (4, "field.team=Iris"),
        (6, "field.units=4"),
        (8, "field.priority=Normal"),
    ] {
        let mut changed = submit;
        changed[index] = value;
        let rejected = f.command(&changed).args(["--apply", token]).output()?;
        assert!(!rejected.status.success(), "{value}");
    }
    let cancel = ["cancel-wait", "--set", &binding];
    let cancel_review = f.manage(&cancel)?;
    assert_ne!(cancel_review["confirm"], token);
    assert!(
        !f.command(&cancel)
            .args(["--apply", token])
            .output()?
            .status
            .success()
    );
    assert_eq!(f.form()?, form);
    let apply = || f.command(&submit).args(["--apply", token]);
    let reply: Value = serde_json::from_slice(&apply().success()?.stdout)?;
    assert_eq!(reply["applied"], true, "{reply}");
    assert_eq!(reply["request"], preview["request"]);
    assert!(reply["wait"].is_null() && reply["confirm"].is_null());
    assert!(!apply().output()?.status.success());
    let row = wait_success(&f.sandbox, PLAN, "finished", 1)?;
    f.assert_no_model_work(&row);
    assert_eq!(
        row["app"]["state"],
        json!({"team":"Orchid","units":3,"priority":"Urgent"})
    );
    let view = f.manage(&[])?;
    assert!(view["wait"].is_null());
    assert_eq!(view["history"].as_array().unwrap().len(), 1);
    assert_eq!(
        view["history"][0]["report"],
        "Dispatch 3 units to Orchid (Urgent)"
    );
    stop(daemon);
    let daemon = start(&f.sandbox, &f.bin)?;
    assert!(!apply().output()?.status.success());
    assert_eq!(f.manage(&[])?["history"], view["history"]);
    stop(daemon);
    Ok(())
}

#[test]
#[ignore = "requires NUO_TEST_APPLICATION_UI_EXT"]
fn expired_dispatch_form_refuses_a_reviewed_submission() -> Result<()> {
    let _serial = crate::support::serial();
    let (f, daemon) = Dispatch::launch(3)?;
    let form = f.form()?;
    let binding = format!("wait={}", form["id"].as_str().unwrap());
    let submit = submission(&binding);
    let preview = f.manage(&submit)?;
    let token = preview["confirm"].as_str().ok_or("missing review token")?;
    let row = wait_for(&f.sandbox, PLAN, |r| r["state"] == "finished")?;
    assert_eq!(row["last_outcome"], "timed_out", "{row}");
    assert!(
        !f.command(&submit)
            .args(["--apply", token])
            .output()?
            .status
            .success()
    );
    assert!(row["app"]["state"].is_null(), "{row}");
    assert!(f.manage(&[])?["wait"].is_null());
    f.assert_no_model_work(&row);
    stop(daemon);
    Ok(())
}
