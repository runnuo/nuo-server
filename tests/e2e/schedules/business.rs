//! Owner form confirmation records a draft. Only a separate host approval
//! can send that draft to the simulated order system.
use super::{ANSWER, seed_parent, streamed, wait_for, wait_success};
use crate::{
    server_binary, start, stop,
    support::{Cli, MockProvider, Result, Sandbox, binary_path},
};
use serde_json::{Value, json};
use std::{path::PathBuf, time::Duration};

mod orders;
mod recovery;

const PLAN: &str = "order-example";

struct Desk {
    sandbox: Sandbox,
    bin: PathBuf,
    mock: MockProvider,
    digest: String,
    root: PathBuf,
    session: String,
    prior_requests: usize,
}

impl Desk {
    fn launch() -> Result<(Self, crate::support::ChildGuard)> {
        let sandbox = Sandbox::new()?;
        let bin = binary_path()?;
        let mock = MockProvider::with_response(ANSWER)?;
        let session = seed_parent(&sandbox, &mock, &bin)?;
        let prior_requests = streamed(&mock).len();
        let root = PathBuf::from(std::env::var("NUO_TEST_BUSINESS_EXT")?);
        let package = root.join("workflow");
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
        let daemon = start(&sandbox, &bin)?;
        let setup = || {
            Cli::new(&bin, &sandbox).args([
                "action",
                "--setup",
                digest,
                PLAN,
                &session,
                "--json",
                "--set",
                "plan.human_wait_secs=300",
            ])
        };
        let preview: Value = serde_json::from_slice(&setup().success()?.stdout)?;
        assert_eq!(preview["decision"], "await_form", "{preview}");
        assert_eq!(preview["trigger"], "run");
        let token = preview["confirm"]
            .as_str()
            .ok_or("missing setup confirmation")?;
        let applied = setup().args(["--apply", token]).success()?;
        let plan: Value = serde_json::from_slice(&applied.stdout)?;
        assert_eq!(plan["applied"], true, "{plan}");
        assert_eq!(plan["plan"], preview["plan"]);
        Cli::new(&bin, &sandbox)
            .args(["action", PLAN, "run", "order-1"])
            .success()?;
        let desk = Self {
            sandbox,
            bin,
            mock,
            digest: digest.to_owned(),
            root,
            session,
            prior_requests,
        };
        let row = wait_for(&desk.sandbox, PLAN, |r| {
            r["app"]["wait"].is_object() || r["last_outcome"].is_string()
        })?;
        assert_eq!(row["state"], "waiting", "{row}");
        assert_eq!(row["app"]["wait"]["header"], "Order draft");
        assert_eq!(row["history"], json!([]));
        assert!(row["app"]["state"].is_null());
        desk.check_draft_cycle(&row);
        Ok((desk, daemon))
    }

    fn check_draft_cycle(&self, row: &Value) {
        assert_eq!(row["session"], self.session);
        assert_eq!(row["attempts"], 1);
        let app = &row["app"];
        assert_eq!(app["id"], "order-draft");
        assert_eq!(app["revision"], self.digest);
        assert_eq!(app["state_version"], 1);
        assert_eq!(app["tasks"], 0);
        assert_eq!(app["requests"], 0);
        assert_eq!(streamed(&self.mock).len(), self.prior_requests);
    }

    fn manage(&self) -> Cli<'_> {
        Cli::new(&self.bin, &self.sandbox)
            .args(["action", "--manage", PLAN, "--json"])
            .timeout(Duration::from_secs(10))
    }

    fn view(&self) -> Result<Value> {
        Ok(serde_json::from_slice(&self.manage().success()?.stdout)?)
    }

    fn form(&self, wait: &str, reference: &str, sku: &str, units: &str) -> Cli<'_> {
        self.manage()
            .args(["submit-form", "--set"])
            .arg(format!("wait={wait}"))
            .arg("--set")
            .arg(format!("field.reference={reference}"))
            .arg("--set")
            .arg(format!("field.sku={sku}"))
            .arg("--set")
            .arg(format!("field.units={units}"))
    }

    fn submit(&self, reference: &str, sku: &str, units: &str) -> Result<Value> {
        let view = self.view()?;
        let wait = view["wait"]["id"].as_str().ok_or("missing form")?;
        let command = || self.form(wait, reference, sku, units);
        let preview: Value = serde_json::from_slice(&command().success()?.stdout)?;
        assert_eq!(preview["applied"], false);
        assert_eq!(preview["wait"], view["wait"]);
        assert_eq!(preview["digest"], self.digest);
        let token = preview["confirm"]
            .as_str()
            .ok_or("missing form confirmation")?;
        let reply = command().args(["--apply", token]).success()?;
        let applied: Value = serde_json::from_slice(&reply.stdout)?;
        assert_eq!(applied["applied"], true);
        assert_eq!(applied["request"], preview["request"]);
        let row = wait_success(&self.sandbox, PLAN, "finished", 1)?;
        self.check_draft_cycle(&row);
        assert_eq!(
            row["app"]["state"],
            json!({
                "reference":reference, "sku":sku, "units":units.parse::<u64>()?
            })
        );
        Ok(row)
    }
}

#[test]
#[ignore = "requires NUO_TEST_BUSINESS_EXT"]
fn installed_form_saves_only_a_draft_after_owner_review() -> Result<()> {
    let _serial = crate::support::serial();
    let (desk, daemon) = Desk::launch()?;
    let orders = desk.sandbox.data_dir().join("order-demo/orders.sqlite3");
    let wait = desk.view()?["wait"].clone();
    assert!(!orders.exists());
    stop(daemon);
    let daemon = start(&desk.sandbox, &desk.bin)?;
    assert_eq!(desk.view()?["wait"], wait);
    let id = wait["id"].as_str().ok_or("missing wait ID")?;
    let form = |reference, sku, units| desk.form(id, reference, sku, units);
    let preview: Value = serde_json::from_slice(&form("PO-000017", "A1", "3").success()?.stdout)?;
    let token = preview["confirm"].as_str().ok_or("missing preview token")?;
    // All three substitutions are valid drafts in their own right.
    for (reference, sku, units) in [
        ("PO-000018", "A1", "3"),
        ("PO-000017", "B2", "3"),
        ("PO-000017", "A1", "4"),
    ] {
        let reply = form(reference, sku, units)
            .args(["--apply", token])
            .output()?;
        assert!(!reply.status.success());
    }
    assert_eq!(desk.view()?["wait"], wait);
    assert!(!orders.exists());
    let row = desk.submit("PO-000017", "A1", "3")?;
    let replay = form("PO-000017", "A1", "3")
        .args(["--apply", token])
        .output()?;
    assert!(!replay.status.success());
    let review = desk.view()?;
    assert!(review["wait"].is_null());
    assert_eq!(review["digest"], desk.digest);
    assert_eq!(review["runtime"]["state"], "finished");
    assert_eq!(review["history"].as_array().unwrap().len(), 1);
    assert_eq!(row["history"][0]["outcome"], "succeeded");
    assert_eq!(row["history"][0]["attempt"]["number"], 1);
    assert!(!orders.exists());
    stop(daemon);
    Ok(())
}
