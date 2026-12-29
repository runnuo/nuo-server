//! The source and follower are two independently verified, installed guests.
//! A trigger is consumed by the worker. Only the owner acknowledges an alert.
use super::{PARENT, inspect, seed_parent, streamed, wait_for, wait_success};
use crate::{
    server_binary, start, stop,
    support::{Cli, MockProvider, Result, Sandbox, binary_path},
};
use serde_json::{Value, json};
use std::{path::PathBuf, time::Duration};

mod edges;
mod recovery;

const TOPIC: &str = "inventory";
const FEED: &str = "stock-feed";
const CHECK: &str = "stock-check";
const READ: &str = "Read inventory";
const VERIFY: &str = "Check local stock";
const SOURCE: &str = "WAREHOUSE_ONLY";
const LOCAL: &str = "LOCAL_COUNTER_ONLY";

struct Relay {
    bin: PathBuf,
    sandbox: Sandbox,
    mock: MockProvider,
    prior: usize,
}

impl Relay {
    fn new() -> Result<Self> {
        let sandbox = Sandbox::new()?;
        let bin = binary_path()?;
        let mock = MockProvider::with_response("Seed inventory session")?;
        let session = seed_parent(&sandbox, &mock, &bin)?;
        let prior = streamed(&mock).len();
        let root = PathBuf::from(std::env::var("NUO_TEST_EVENTS_EXT")?);
        let install = |name: &str| -> Result<String> {
            let package = root.join(name);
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
                .ok_or("missing installed digest")?;
            assert_eq!(verification["package"]["digest"], digest);
            Ok(digest.to_owned())
        };
        let source = install("source")?;
        let follower = install("follower")?;
        assert_ne!(source, follower);
        let relay = Self {
            bin,
            sandbox,
            mock,
            prior,
        };
        relay.configure(&format!(
            r#"
[collaboration]
spawn=["explore"]
[[schedules]]
id="{FEED}"
session="{session}"
role="explore"
prompt="{SOURCE}"
on_event="{TOPIC}"
cooldown_secs=1
max_runs=12
tracking={{notify="high"}}
[schedules.app]
id="stock-signal"
sha256="{source}"
state_version=1
max_tasks=1

[[schedules]]
id="{CHECK}"
session="{session}"
role="explore"
prompt="{LOCAL}"
on_change="{FEED}"
cooldown_secs=1
max_runs=12
[schedules.app]
id="stock-follow"
sha256="{follower}"
state_version=1
max_tasks=1
"#
        ))?;
        relay.source("low");
        Ok(relay)
    }

    fn configure(&self, config: &str) -> Result<()> {
        self.sandbox
            .write_file(&self.sandbox.config_dir().join("server.toml"), config)
    }

    fn config(&self) -> Result<String> {
        Ok(std::fs::read_to_string(
            self.sandbox.config_dir().join("server.toml"),
        )?)
    }

    fn emit(&self, id: &str) -> Result<Value> {
        inspect(&self.sandbox, &["emit", TOPIC, id])
    }

    fn source(&self, status: &str) {
        self.route(status, "ready");
    }

    fn route(&self, status: &str, local: &str) {
        let (source, follower) = (status.to_owned(), local.to_owned());
        self.mock.set_stream_router(move |body| {
            let reply = if body.contains(READ) {
                &source
            } else if body.contains(VERIFY) {
                &follower
            } else {
                return None;
            };
            Some(json!({"role":"assistant","content":reply}))
        });
    }

    fn counts(&self, producer: usize, consumer: usize) {
        let calls = streamed(&self.mock).split_off(self.prior);
        assert_eq!(calls.len(), producer + consumer);
        let mut reads = 0;
        for call in calls {
            let messages = call["messages"].to_string();
            let source = messages.contains(READ);
            reads += usize::from(source);
            assert_eq!(messages.contains(VERIFY), !source, "{messages}");
            assert_eq!(messages.contains(SOURCE), source, "{messages}");
            assert_eq!(messages.contains(LOCAL), !source, "{messages}");
            for marker in [
                PARENT,
                "PRIVATE_EVENT_",
                "SOURCE_ONLY",
                "example.org/stock/a1",
                "stock-a1",
            ] {
                assert!(!messages.contains(marker), "{messages}");
            }
        }
        assert_eq!(reads, producer);
    }
}

#[test]
#[ignore = "requires NUO_TEST_EVENTS_EXT"]
fn installed_pair_coalesces_signals_and_checks_each_changed_key_once() -> Result<()> {
    let _serial = crate::support::serial();
    let relay = Relay::new()?;
    let a = relay.emit("PRIVATE_EVENT_A")?;
    let b = relay.emit("PRIVATE_EVENT_B")?;
    assert_eq!(a["accepted"], true);
    assert_eq!(b["accepted"], true);
    assert_ne!(a["token"], b["token"]);
    let replay = relay.emit("PRIVATE_EVENT_A")?;
    assert_eq!(replay["accepted"], false);
    assert_eq!(replay["token"], b["token"]);
    let daemon = start(&relay.sandbox, &relay.bin)?;
    let feed = wait_success(&relay.sandbox, FEED, "watching", 1)?;
    let checked = wait_success(&relay.sandbox, CHECK, "watching", 1)?;
    assert_eq!(feed["history"][0]["attempt"]["event"]["signal"], b["token"]);
    assert_eq!(feed["history"][0]["changed"], 1);
    assert_eq!(
        feed["latest_change"]["findings"][0]["summary"],
        "SOURCE_ONLY low"
    );
    assert_eq!(
        checked["history"][0]["attempt"]["event"],
        json!({"change":1})
    );
    assert_eq!(
        checked["app"]["state"],
        json!({"source_attempt":1,"status":"ready"})
    );
    assert!(!checked.to_string().contains("SOURCE_ONLY"));
    assert!(!checked.to_string().contains("PRIVATE_EVENT_"));
    relay.counts(1, 1);
    stop(daemon);

    assert_eq!(relay.emit("PRIVATE_EVENT_B")?["accepted"], false);
    relay.emit("PRIVATE_EVENT_C")?;
    let daemon = start(&relay.sandbox, &relay.bin)?;
    let same = wait_success(&relay.sandbox, FEED, "watching", 2)?;
    assert_eq!(same["history"][0]["changed"], 0);
    assert_eq!(same["latest_change"], feed["latest_change"]);
    relay.route("stocked", "hold");
    relay.emit("PRIVATE_EVENT_D")?;
    wait_success(&relay.sandbox, FEED, "watching", 3)?;
    let latest = wait_success(&relay.sandbox, CHECK, "watching", 2)?;
    assert_eq!(latest["history"][1], checked["history"][0]);
    assert_eq!(
        latest["history"][0]["attempt"]["event"],
        json!({"change":3})
    );
    assert_eq!(
        latest["app"]["state"],
        json!({"source_attempt":3,"status":"hold"})
    );
    relay.counts(3, 2);
    stop(daemon);

    // Consuming a change does not mark the operator's alert as read.
    let alerts = || inspect(&relay.sandbox, &["inbox"]);
    let inbox = alerts()?;
    assert_eq!(inbox.as_array().unwrap().len(), 2);
    for invalid in ["2", "4"] {
        let out = Cli::new(&server_binary(), &relay.sandbox)
            .args(["schedule", "ack", FEED, invalid])
            .output()?;
        assert!(!out.status.success());
        assert_eq!(alerts()?, inbox);
    }
    let ack = |n: &str| inspect(&relay.sandbox, &["ack", FEED, n]);
    assert_eq!(ack("1")?["acknowledged_through"], 1);
    let remaining = alerts()?;
    assert_eq!(remaining.as_array().unwrap().len(), 1);
    assert_eq!(remaining[0]["attempt"], 3);
    assert_eq!(ack("3")?["acknowledged_through"], 3);
    assert_eq!(ack("1")?["acknowledged_through"], 3);
    assert_eq!(alerts()?, json!([]));
    Ok(())
}
