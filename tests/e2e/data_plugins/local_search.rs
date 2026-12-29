//! Exercise two separately approved native readers on one resumed role.
//! Only the secondary reader in a private test copy can simulate faults.
use super::{Fixture, Result, install_readers, plugin};
use crate::support::{ChildGuard, serial};
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

const MANUAL: &str = "refund 退款 INTERNAL-721";
const HANDBOOK: &str = "Refund checklist / 退款清单 — Match the order ID and receipt before routing a refund. 退款前先核对订单号与收据。";

fn manual(revision: &str) -> Value {
    json!({"source":"knowledge:manual",
        "citation":format!("knowledge refund@{revision}#1 · private/refunds.md"),
        "text":MANUAL,"truncated":false})
}

fn instrument(f: &Fixture, source: &Path) -> Result<PathBuf> {
    let root = f.sandbox.workspace().join("reference-desk");
    for path in [
        "plugin.toml",
        "agents/researcher/agent.toml",
        "tools/handbook/tool.toml",
        "tools/handbook/bin/handbook_search",
        "tools/policy-glossary/tool.toml",
    ] {
        let dest = root.join(path);
        fs::create_dir_all(dest.parent().unwrap())?;
        fs::copy(source.join(path), dest)?;
    }
    let bin = root.join("tools/policy-glossary/bin/policy_glossary");
    let trace = serde_json::to_string(&f.sandbox.workspace().join("calls.jsonl"))?;
    let script = include_str!("local_search/reader.py");
    f.sandbox.write_file(
        &bin,
        format!("#!/usr/bin/env python3\nCALLS = {trace}\n{script}"),
    )?;
    fs::set_permissions(bin, fs::Permissions::from_mode(0o755))?;
    Ok(root)
}

struct Desk {
    f: Fixture,
    role: String,
    handbook: String,
    glossary: String,
    session: Option<String>,
}

impl Desk {
    fn install(instrumented: bool) -> Result<(Self, ChildGuard)> {
        let f = Fixture::empty()?;
        let mut path = PathBuf::from(std::env::var("NUO_TEST_LOCAL_SEARCH_EXT")?);
        if instrumented {
            path = instrument(&f, &path)?;
        }
        let server = f.start()?;
        let (role, readers) = install_readers(
            &f,
            path.to_str().ok_or("invalid extension path")?,
            "reference-desk",
            "researcher",
            &["handbook", "policy-glossary"],
        )?;
        let [handbook, glossary]: [String; 2] =
            readers.try_into().map_err(|_| "expected two readers")?;
        assert_ne!(handbook, glossary);
        crate::stop(server);
        let server = f.start()?;
        Ok((
            Self {
                f,
                role,
                handbook,
                glossary,
                session: None,
            },
            server,
        ))
    }

    fn glossary(&self, citation: &str, text: &str) -> Value {
        json!({"source":format!("{}/lookup_policy_term", self.glossary),
            "citation":citation,"text":text,"truncated":false})
    }

    fn put_manual(&self, readers: Value) -> Result<String> {
        let doc = self.f.request(
            "documents",
            json!({"action":"put","scope":"manual","document":{
                "id":"refund","source":"private/refunds.md","text":MANUAL,"readers":readers
            }}),
        )?;
        Ok(doc["revision"]
            .as_str()
            .ok_or("missing document revision")?
            .to_owned())
    }

    // Check the entire set of passages in model input, including earlier turns.
    // The loopback model never quotes evidence in its answers.
    fn turn(&mut self, query: &str, extra: &[Value]) -> Result<String> {
        let before = self.f.mock.request_count();
        let cli = self.f.cli().args(["--headless", "--json", "-p", query]);
        let output = if self.session.is_some() {
            cli.arg("--resume")
        } else {
            cli.args(["--role", &self.role])
        }
        .success()?;
        let events: Vec<Value> = String::from_utf8(output.stdout)?
            .lines()
            .map(serde_json::from_str)
            .collect::<serde_json::Result<_>>()?;
        let id = events[0]["session_id"].as_str().ok_or("missing session")?;
        assert_eq!(self.session.get_or_insert_with(|| id.to_owned()), id);
        assert_eq!(events.last().unwrap()["type"], "round_completed");
        let requests: Vec<_> = self
            .f
            .mock
            .requests()
            .iter()
            .skip(before)
            .filter_map(|request| request.json())
            .filter(|body| body["stream"] == true)
            .collect();
        assert_eq!(requests.len(), 1);
        let messages = requests[0]["messages"]
            .as_array()
            .ok_or("missing messages")?;
        assert!(
            messages.last().unwrap()["content"]
                .as_str()
                .unwrap()
                .contains(query)
        );
        let rows: Vec<Value> = messages
            .iter()
            .filter_map(|msg| msg["content"].as_str())
            .flat_map(str::lines)
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter(|row| row.get("source").is_some())
            .collect();
        let mut expected = vec![
            json!({"source":format!("{}/search_handbook", self.handbook),
            "citation":"handbook/v1#refund","text":HANDBOOK,"truncated":false}),
        ];
        expected.extend_from_slice(extra);
        assert_eq!(rows, expected, "{messages:?}");
        let body = requests[0].to_string();
        assert!(!body.contains("DISPLAY-ONLY-616"));
        Ok(body)
    }

    fn calls(&self, expected: &[&str]) -> Result<()> {
        let logged = fs::read_to_string(self.f.sandbox.workspace().join("calls.jsonl"))?;
        let actual: Vec<Value> = logged
            .lines()
            .map(serde_json::from_str)
            .collect::<serde_json::Result<_>>()?;
        let expected: Vec<Value> = expected
            .iter()
            .map(|query| json!({"query":query,"limit":6}))
            .collect();
        assert_eq!(actual, expected);
        Ok(())
    }
}

#[test]
#[ignore = "requires NUO_TEST_LOCAL_SEARCH_EXT"]
fn installed_readers_keep_distinct_citations_and_live_document_grants() -> Result<()> {
    let _serial = serial();
    let (mut desk, _server) = Desk::install(false)?;
    let revision = desk.put_manual(json!([]))?;
    let glossary = desk.glossary(
        "glossary/v1#refund",
        "refund (退款) — A refund returns funds from the merchant to the customer.",
    );
    let private_absent = |body: String| {
        for secret in ["INTERNAL-721", "private/refunds.md", &revision] {
            assert!(!body.contains(secret));
        }
    };
    private_absent(desk.turn("refund", std::slice::from_ref(&glossary))?);
    let grant = |readers: Value| json!({"action":"set_readers","scope":"manual","id":"refund","readers":readers});
    desk.f
        .request("documents", grant(json!([{"role": desk.role}])))?;
    desk.turn("退款", &[glossary.clone(), manual(&revision)])?;
    desk.f.request("documents", grant(json!([])))?;
    private_absent(desk.turn("refund", &[glossary])?);
    Ok(())
}

#[test]
#[ignore = "requires NUO_TEST_LOCAL_SEARCH_EXT"]
fn revoked_reader_stops_receiving_prompts() -> Result<()> {
    let _serial = serial();
    let (mut desk, _server) = Desk::install(true)?;
    let valid = desk.glossary("fixture/v1#refund", "SECONDARY-428");
    desk.turn("refund", std::slice::from_ref(&valid))?;
    plugin(&desk.f, &["revoke", "tool", &desk.glossary])?;
    let body = desk.turn("退款", &[])?;
    assert!(!body.contains("SECONDARY-428"));
    desk.calls(&["refund"])?;
    plugin(&desk.f, &["approve", "tool", &desk.glossary])?;
    desk.turn("refund recovered", &[valid])?;
    desk.calls(&["refund", "refund recovered"])
}

fn isolated_failure(query: &str) -> Result<()> {
    let (mut desk, _server) = Desk::install(true)?;
    let revision = desk.put_manual(json!([{"role":desk.role}]))?;
    let body = desk.turn(query, &[manual(&revision)])?;
    for secret in ["fixture/v1", "SECONDARY-428", "UNATTRIBUTED-812"] {
        assert!(!body.contains(secret));
    }
    desk.calls(&[query])?;
    desk.turn(
        "refund recovered",
        &[
            desk.glossary("fixture/v1#refund", "SECONDARY-428"),
            manual(&revision),
        ],
    )?;
    desk.calls(&[query, "refund recovered"])
}

#[test]
#[ignore = "requires NUO_TEST_LOCAL_SEARCH_EXT"]
fn interrupted_reader_cannot_publish_partial_output() -> Result<()> {
    let _serial = serial();
    isolated_failure("refund interrupted")
}

#[test]
#[ignore = "requires NUO_TEST_LOCAL_SEARCH_EXT"]
fn malformed_batch_drops_even_its_valid_prefix() -> Result<()> {
    let _serial = serial();
    isolated_failure("refund malformed")
}

#[test]
#[ignore = "requires NUO_TEST_LOCAL_SEARCH_EXT"]
fn failed_reader_cannot_publish_plausible_hits() -> Result<()> {
    let _serial = serial();
    isolated_failure("refund failed")
}

#[test]
#[ignore = "requires NUO_TEST_LOCAL_SEARCH_EXT"]
fn stalled_reader_does_not_block_next_turn() -> Result<()> {
    let _serial = serial();
    isolated_failure("refund stall")
}
