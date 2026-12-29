//! Install all participants in a new instance. Never synthesize a role or a
//! tool grant from a display name. Each installed ID belongs to this revision.
use crate::{
    knowledge::Fixture,
    support::{ChildGuard, Cli, MockProvider, Result},
};
use nuo_protocol::{PluginAdmission, PluginInventory};
use serde_json::{Value, json};
use std::time::Duration;

mod queue;
mod review;

const COORDINATOR: &str = "DISPATCH_COORDINATOR";
const PLANNER: &str = "DISPATCH_PLANNER";
const REVIEWER: &str = "DISPATCH_REVIEWER";

struct Desk {
    f: Fixture,
    parent: String,
    planner: String,
    reviewer: String,
    reader: String,
}

fn plugin(f: &Fixture, args: &[&str]) -> Result<Vec<u8>> {
    Ok(Cli::new(&crate::server_binary(), &f.sandbox)
        .arg("plugin")
        .args(args.iter().copied())
        .success()?
        .stdout)
}

fn inventory(f: &Fixture) -> Result<PluginInventory> {
    Ok(serde_json::from_slice(&plugin(f, &["list", "--json"])?)?)
}

impl Desk {
    fn install() -> Result<Self> {
        let path = std::env::var("NUO_TEST_COLLABORATION_EXT")?;
        let f = Fixture::empty()?;
        let daemon = f.start()?;
        let checked: Value = serde_json::from_slice(&plugin(&f, &["check", &path])?)?;
        let digest = checked["digest"]
            .as_str()
            .ok_or("missing dispatch digest")?;
        plugin(&f, &["install", &path])?;
        plugin(&f, &["activate", digest, "tools", "dispatch-notes"])?;
        for id in ["coordinator", "planner", "reviewer"] {
            plugin(&f, &["activate", digest, "agents", id])?;
        }
        let installed = inventory(&f)?;
        let member = |name: &str| -> Result<String> {
            let entry = installed
                .entries
                .iter()
                .find(|e| {
                    e.origin.as_ref().is_some_and(|o| {
                        o.extension == "dispatch-desk" && o.revision == digest && o.member == name
                    })
                })
                .ok_or("missing dispatch member")?;
            if name != "dispatch-notes" {
                assert_eq!(entry.admission, PluginAdmission::NotRequired);
            }
            Ok(entry.id.clone())
        };
        let reader = member("dispatch-notes")?;
        plugin(&f, &["approve", "tool", &reader])?;
        crate::stop(daemon);
        let desk = Self {
            parent: member("coordinator")?,
            planner: member("planner")?,
            reviewer: member("reviewer")?,
            reader,
            f,
        };
        desk.configure(true, "")?;
        Ok(desk)
    }

    fn configure(&self, allow_tool: bool, extra: &str) -> Result<()> {
        let Self {
            f,
            planner,
            reviewer,
            reader,
            ..
        } = self;
        let tools = if allow_tool {
            vec![format!("{planner}/{reader}/lookup_dispatch")]
        } else {
            Vec::new()
        };
        f.sandbox.write_file(
            &f.sandbox.config_dir().join("server.toml"),
            format!(
                r#"[collaboration]
spawn = ["{planner}", "{reviewer}"]
delegated_tools = {tools:?}
{extra}
"#
            ),
        )
    }

    fn run(&self, text: &str, resume: bool) -> Result<Vec<Value>> {
        let mut cmd =
            self.f
                .cli()
                .args(["--headless", "--role", &self.parent, "--json", "-p", text]);
        if resume {
            cmd = cmd.arg("--resume");
        }
        let lines = String::from_utf8(cmd.success()?.stdout)?;
        Ok(lines
            .lines()
            .map(serde_json::from_str)
            .collect::<serde_json::Result<_>>()?)
    }

    fn calls(&self) -> Vec<Value> {
        self.f
            .mock
            .requests()
            .into_iter()
            .filter_map(|r| r.json())
            .filter(|b| b["stream"] == true)
            .collect()
    }
}
