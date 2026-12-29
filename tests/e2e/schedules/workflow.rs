//! The same installed ABI 4 package drives on-demand and scheduled decisions.
use super::{Cli, Result, streamed};
use crate::{knowledge::Fixture, server_binary, stop};
use nuo_protocol::PluginInventory;
use serde_json::{Value, json};
use std::time::Duration;

mod interactive;
mod scheduled;

const PLANNER: &str = "REORDER_PLANNER";
const REVIEWER: &str = "REORDER_REVIEWER";
const WORKFLOW: &str = "reorder-plan";

struct Desk {
    f: Fixture,
    parent: String,
    counter: String,
    planner: String,
    reviewer: String,
    reader: String,
    digest: String,
}

fn plugin(f: &Fixture, args: &[&str]) -> Result<Vec<u8>> {
    Ok(Cli::new(&server_binary(), &f.sandbox)
        .arg("plugin")
        .args(args.iter().copied())
        .success()?
        .stdout)
}

fn activate(f: &Fixture, path: &str) -> Result<(PluginInventory, String, String)> {
    let checked: Value = serde_json::from_slice(&plugin(f, &["check", path])?)?;
    let revision = checked["digest"].as_str().ok_or("missing revision")?;
    plugin(f, &["install", path])?;
    plugin(f, &["activate", revision, "tools", "stock-reader"])?;
    for agent in ["coordinator", "counter", "planner", "reviewer"] {
        plugin(f, &["activate", revision, "agents", agent])?;
    }
    plugin(f, &["activate", revision, "workflows", WORKFLOW])?;
    let inventory: PluginInventory = serde_json::from_slice(&plugin(f, &["list", "--json"])?)?;
    let digest = inventory
        .bundles
        .iter()
        .find(|b| {
            b.manifest.id == WORKFLOW
                && b.manifest
                    .origin
                    .as_ref()
                    .is_some_and(|o| o.revision == revision)
        })
        .ok_or("workflow not activated")?
        .digest
        .clone();
    assert_ne!(revision, digest);
    Ok((inventory, revision.into(), digest))
}

impl Desk {
    fn install() -> Result<Self> {
        let f = Fixture::empty()?;
        let daemon = f.start()?;
        let (inventory, revision, digest) = activate(&f, &std::env::var("NUO_TEST_WORKFLOW_EXT")?)?;
        let member = |name: &str| -> Result<String> {
            Ok(inventory
                .entries
                .iter()
                .find(|e| {
                    e.origin.as_ref().is_some_and(|o| {
                        o.revision == revision && o.extension == "reorder-desk" && o.member == name
                    })
                })
                .ok_or("missing reorder member")?
                .id
                .clone())
        };
        let reader = member("stock-reader")?;
        plugin(&f, &["approve", "tool", &reader])?;
        stop(daemon);
        Ok(Self {
            parent: member("coordinator")?,
            counter: member("counter")?,
            planner: member("planner")?,
            reviewer: member("reviewer")?,
            reader,
            digest,
            f,
        })
    }

    fn config(&self) -> String {
        let Self {
            counter,
            planner,
            reviewer,
            reader,
            digest,
            ..
        } = self;
        format!(
            r#"[collaboration]
spawn = ["{counter}", "{planner}", "{reviewer}"]
workflows = ["{digest}"]
delegated_tools = ["{counter}/{reader}/lookup_stock"]
"#
        )
    }

    fn configure(&self, text: &str) -> Result<()> {
        self.f
            .sandbox
            .write_file(&self.f.sandbox.config_dir().join("server.toml"), text)
    }

    fn seed(&self) -> Result<String> {
        self.configure(&self.config())?;
        let daemon = self.f.start()?;
        let (session, _) = self.f.turn(&self.parent, "Prepare a replenishment plan")?;
        stop(daemon);
        Ok(session)
    }

    fn route(&self) {
        self.f.mock.set_stream_router(|body| {
            let call: Value = serde_json::from_str(body).ok()?;
            let messages = call["messages"].to_string();
            let text = if messages.contains(PLANNER) {
                "reorder 3"
            } else if messages.contains(REVIEWER) {
                "approved"
            } else {
                return None;
            };
            Some(json!({"role":"assistant","content":text}))
        });
    }
}
