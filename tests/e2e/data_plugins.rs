//! Exercise independent extensions using only the public plugin and data CLIs.
//! Start each test without any test-local role definitions.
use crate::{
    knowledge::Fixture,
    support::{Cli, Result},
};
use serde_json::Value;

mod analysis;
mod local_search;
mod memory;
mod rag;

pub(super) fn install(
    f: &Fixture,
    env: &str,
    extension: &str,
    agent: &str,
    tool: Option<&str>,
) -> Result<(String, Option<String>)> {
    let (role, mut readers) =
        install_readers(f, &std::env::var(env)?, extension, agent, tool.as_slice())?;
    Ok((role, readers.pop()))
}

fn plugin(f: &Fixture, args: &[&str]) -> Result<Vec<u8>> {
    Ok(Cli::new(&crate::server_binary(), &f.sandbox)
        .arg("plugin")
        .args(args.iter().copied())
        .success()?
        .stdout)
}

fn install_readers(
    f: &Fixture,
    path: &str,
    extension: &str,
    agent: &str,
    tools: &[&str],
) -> Result<(String, Vec<String>)> {
    let checked: Value = serde_json::from_slice(&plugin(f, &["check", path])?)?;
    let revision = checked["digest"].as_str().ok_or("missing digest")?;
    plugin(f, &["install", path])?;
    for tool in tools {
        plugin(f, &["activate", revision, "tools", tool])?;
    }
    plugin(f, &["activate", revision, "agents", agent])?;
    let inventory: nuo_protocol::PluginInventory =
        serde_json::from_slice(&plugin(f, &["list", "--json"])?)?;
    let member = |name: &str| {
        inventory
            .entries
            .iter()
            .find(|entry| {
                entry.origin.as_ref().is_some_and(|o| {
                    o.extension == extension && o.revision == revision && o.member == name
                })
            })
            .map(|entry| entry.id.clone())
            .ok_or("missing activated extension member")
    };
    let role = member(agent)?;
    let mut readers = Vec::new();
    for name in tools {
        let id = member(name)?;
        plugin(f, &["approve", "tool", &id])?;
        readers.push(id);
    }
    Ok((role, readers))
}

fn evidence(content: &str, source: &str) -> Option<Value> {
    content
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|entry| entry["source"] == source)
}
