//! Observe consumption while the upstream connection is still open. A
//! missing reply cannot undo a claim or acknowledge an operator alert.
use super::*;

#[test]
#[ignore = "requires NUO_TEST_EVENTS_EXT"]
fn killed_follower_keeps_the_claim_and_only_runs_for_a_new_change() -> Result<()> {
    let _serial = crate::support::serial();
    let relay = Relay::new()?;
    let pending = relay.mock.hold_request(VERIFY);
    relay.emit("PRIVATE_EVENT_FIRST")?;
    let daemon = start(&relay.sandbox, &relay.bin)?;
    let held = pending.recv_timeout(Duration::from_secs(12))?;
    let active = inspect(&relay.sandbox, &["show", CHECK])?;
    assert_eq!(active["active"]["event"], json!({"change":1}));
    assert_eq!(active["app"]["tasks"], 1);
    assert!(active["history"].as_array().unwrap().is_empty());
    relay.counts(1, 1);
    drop(daemon);
    drop(held);

    let daemon = start(&relay.sandbox, &relay.bin)?;
    let row = wait_for(&relay.sandbox, CHECK, |r| r["last_outcome"].is_string())?;
    assert_eq!(row["last_outcome"], "interrupted", "{row}");
    assert_eq!(row["history"][0]["attempt"], active["active"]);
    assert_eq!(row["app"]["incomplete"], true);
    assert!(row["app"]["state"].is_null());
    assert_eq!(inspect(&relay.sandbox, &["inbox"])?[0]["attempt"], 1);
    assert_eq!(relay.emit("PRIVATE_EVENT_FIRST")?["accepted"], false);
    relay.emit("PRIVATE_EVENT_SAME")?;
    let same = wait_success(&relay.sandbox, FEED, "watching", 2)?;
    assert_eq!(same["history"][0]["changed"], 0);
    relay.source("stocked");
    relay.emit("PRIVATE_EVENT_NEXT")?;
    wait_success(&relay.sandbox, FEED, "watching", 3)?;
    let recovered = wait_for(&relay.sandbox, CHECK, |r| {
        r["attempts"] == 2 && r["state"] == "watching"
    })?;
    assert_eq!(recovered["last_outcome"], "succeeded", "{recovered}");
    assert_eq!(recovered["history"][1], row["history"][0]);
    assert_eq!(
        recovered["history"][0]["attempt"]["event"],
        json!({"change":3})
    );
    assert_eq!(
        recovered["app"]["state"],
        json!({"source_attempt":3,"status":"ready"})
    );
    assert_eq!(recovered["app"]["charges"][0]["outcome"], "interrupted");
    relay.counts(3, 2);
    stop(daemon);
    Ok(())
}

#[test]
#[ignore = "requires NUO_TEST_EVENTS_EXT"]
fn superseded_check_cannot_publish_its_late_reply() -> Result<()> {
    let _serial = crate::support::serial();
    let relay = Relay::new()?;
    let pending = relay.mock.hold_request(VERIFY);
    relay.emit("low-1")?;
    let daemon = start(&relay.sandbox, &relay.bin)?;
    let held = pending.recv_timeout(Duration::from_secs(12))?;
    relay.route("stocked", "hold");
    relay.emit("stocked-2")?;
    let latest = wait_success(&relay.sandbox, FEED, "watching", 2)?;
    assert_eq!(latest["latest_change"]["attempt"], 2);
    held.send()?;
    let result = wait_for(&relay.sandbox, CHECK, |r| {
        r["attempts"] == 2 && r["state"] == "watching"
    })?;
    let history = &result["history"];
    assert_eq!(history[1]["attempt"]["event"], json!({"change":1}));
    assert_eq!(history[1]["outcome"], "cancelled");
    assert_eq!(history[1]["detail"], "Upstream evidence changed");
    assert_eq!(history[0]["attempt"]["event"], json!({"change":2}));
    assert_eq!(history[0]["outcome"], "succeeded");
    assert_eq!(
        result["app"]["state"],
        json!({"source_attempt":2,"status":"hold"})
    );
    assert!(!result.to_string().contains("Local stock ready"));
    relay.counts(2, 2);
    stop(daemon);
    Ok(())
}

#[test]
#[ignore = "requires NUO_TEST_EVENTS_EXT"]
fn plain_follower_cannot_publish_a_stale_finding_to_the_inbox() -> Result<()> {
    let _serial = crate::support::serial();
    let relay = Relay::new()?;
    // A tracked text subscriber receives framed findings. A superseded
    // reply must never enter its own memory, alerts or downstream feed.
    let config = relay.config()?;
    let (plain, _) = config.rsplit_once("[schedules.app]").unwrap();
    relay.configure(&format!("{plain}tracking={{notify=\"high\"}}\n"))?;
    let route = |reading: &'static str, answer: &'static str| {
        relay.mock.set_stream_router(move |body| {
            let text = if body.contains(READ) {
                reading.to_owned()
            } else if body.contains(LOCAL) {
                json!({"findings":[{"key":"recheck","summary":answer,
                    "priority":"high","url":"https://example.org/local"}]})
                .to_string()
            } else {
                return None;
            };
            Some(json!({"role":"assistant","content":text}))
        });
    };
    route("low", "STALE_REVIEW");
    let pending = relay.mock.hold_request(LOCAL);
    relay.emit("PRIVATE_EVENT_ONE")?;
    let daemon = start(&relay.sandbox, &relay.bin)?;
    let held = pending.recv_timeout(Duration::from_secs(12))?;
    route("stocked", "FRESH_REVIEW");
    relay.emit("PRIVATE_EVENT_TWO")?;
    wait_success(&relay.sandbox, FEED, "watching", 2)?;
    held.send()?;
    let row = wait_for(&relay.sandbox, CHECK, |r| {
        r["attempts"] == 2 && r["state"] == "watching"
    })?;
    assert_eq!(row["history"][1]["outcome"], "cancelled", "{row}");
    assert_eq!(row["history"][0]["outcome"], "succeeded");
    assert_eq!(
        row["latest_change"]["findings"][0]["summary"],
        "FRESH_REVIEW"
    );
    assert!(!row.to_string().contains("STALE_REVIEW"));
    let alerts = inspect(&relay.sandbox, &["inbox"])?;
    assert!(alerts.to_string().contains("FRESH_REVIEW"));
    assert!(!alerts.to_string().contains("STALE_REVIEW"));
    let calls = streamed(&relay.mock).split_off(relay.prior);
    assert_eq!(calls.len(), 4);
    for (n, evidence) in [(1, "SOURCE_ONLY low"), (3, "SOURCE_ONLY stocked")] {
        let messages = calls[n]["messages"].to_string();
        super::super::check_evidence(&messages, evidence);
        for private in [PARENT, SOURCE, "PRIVATE_EVENT_", "STALE_REVIEW"] {
            assert!(!messages.contains(private), "{messages}");
        }
    }
    stop(daemon);
    Ok(())
}

#[test]
#[ignore = "requires NUO_TEST_EVENTS_EXT"]
fn rejected_readings_and_reports_alone_never_publish_changes() -> Result<()> {
    let _serial = crate::support::serial();
    let relay = Relay::new()?;
    relay.source("low followed by extra instructions");
    relay.emit("untrusted")?;
    let daemon = start(&relay.sandbox, &relay.bin)?;
    let bad = wait_for(&relay.sandbox, FEED, |r| r["last_outcome"].is_string())?;
    assert_eq!(bad["last_outcome"], "failed", "{bad}");
    assert!(bad["latest_change"].is_null() && bad["app"]["state"].is_null());
    relay.source("quiet");
    relay.emit("report-only")?;
    let quiet = wait_for(&relay.sandbox, FEED, |r| {
        r["attempts"] == 2 && r["state"] == "watching"
    })?;
    assert_eq!(quiet["last_outcome"], "succeeded", "{quiet}");
    assert_eq!(quiet["history"][0]["changed"], 0);
    assert!(quiet["latest_change"].is_null());
    assert_eq!(quiet["app"]["state"]["status"], "quiet");
    assert_eq!(inspect(&relay.sandbox, &["inbox"])?, json!([]));

    relay.source("low");
    relay.emit("valid")?;
    wait_success(&relay.sandbox, FEED, "watching", 3)?;
    let checked = wait_success(&relay.sandbox, CHECK, "watching", 1)?;
    assert_eq!(
        checked["app"]["state"],
        json!({"source_attempt":3,"status":"ready"})
    );
    relay.counts(3, 1);
    stop(daemon);
    Ok(())
}
