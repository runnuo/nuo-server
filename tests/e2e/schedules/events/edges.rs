//! Use the real configuration reader and persisted attempt IDs to check
//! which changes are eligible for the installed follower.
use super::*;

#[test]
#[ignore = "requires NUO_TEST_EVENTS_EXT"]
fn installed_follower_rejects_cross_session_or_untracked_sources() -> Result<()> {
    let _serial = crate::support::serial();
    let relay = Relay::new()?;
    let original = relay.config()?;
    for invalid in [
        original.replacen("session=\"", "session=\"foreign-", 1),
        original.replace(r#"tracking={notify="high"}"#, ""),
    ] {
        assert_ne!(invalid, original);
        relay.configure(&invalid)?;
        let out = Cli::new(&server_binary(), &relay.sandbox)
            .args(["schedule", "list"])
            .output()?;
        assert!(!out.status.success());
        let error = String::from_utf8_lossy(&out.stderr);
        assert!(
            error.contains(&format!(
                "source '{FEED}' must track findings in the same session"
            )),
            "{error}"
        );
    }
    relay.configure(&original)?;
    let row = inspect(&relay.sandbox, &["show", CHECK])?;
    assert_eq!(row["on_change"], FEED);
    assert_eq!(row["attempts"], 0);
    relay.counts(0, 0);
    Ok(())
}

#[test]
#[ignore = "requires NUO_TEST_EVENTS_EXT"]
fn unrelated_keys_are_consumed_without_a_model_task_across_restart() -> Result<()> {
    let _serial = crate::support::serial();
    let relay = Relay::new()?;
    relay.source("note");
    assert_eq!(relay.emit("bulletin-1")?["accepted"], true);
    let daemon = start(&relay.sandbox, &relay.bin)?;
    let first = wait_success(&relay.sandbox, FEED, "watching", 1)?;
    assert_eq!(first["latest_change"]["findings"][0]["key"], "bulletin");
    let skipped = wait_success(&relay.sandbox, CHECK, "watching", 1)?;
    assert_eq!(
        skipped["history"][0]["attempt"]["event"],
        json!({"change":1})
    );
    assert_eq!(skipped["app"]["tasks"], 0);
    assert!(skipped["app"]["state"].is_null());
    assert_eq!(inspect(&relay.sandbox, &["inbox"])?, json!([]));
    relay.counts(1, 0);
    stop(daemon);

    relay.source("note");
    assert_eq!(relay.emit("bulletin-2")?["accepted"], true);
    let daemon = start(&relay.sandbox, &relay.bin)?;
    let same = wait_success(&relay.sandbox, FEED, "watching", 2)?;
    assert_eq!(same["history"][0]["changed"], 0);
    assert_eq!(same["latest_change"], first["latest_change"]);
    relay.source("low");
    assert_eq!(relay.emit("stock-change")?["accepted"], true);
    wait_success(&relay.sandbox, FEED, "watching", 3)?;
    let checked = wait_success(&relay.sandbox, CHECK, "watching", 2)?;
    assert_eq!(checked["history"][1], skipped["history"][0]);
    assert_eq!(
        checked["history"][0]["attempt"]["event"],
        json!({"change":3})
    );
    assert_eq!(checked["app"]["tasks"], 1);
    assert_eq!(
        checked["app"]["state"],
        json!({"source_attempt":3,"status":"ready"})
    );
    relay.counts(3, 1);
    stop(daemon);
    Ok(())
}

#[test]
#[ignore = "requires NUO_TEST_EVENTS_EXT"]
fn a_paused_follower_consumes_only_the_latest_change_independently_of_inbox_ack() -> Result<()> {
    let _serial = crate::support::serial();
    let relay = Relay::new()?;
    let original = relay.config()?;
    let key = format!("id=\"{CHECK}\"");
    let paused = original.replace(&key, &format!("{key}\nenabled=false"));
    assert_ne!(paused, original);
    relay.configure(&paused)?;

    relay.source("low");
    relay.emit("stock-low")?;
    let daemon = start(&relay.sandbox, &relay.bin)?;
    wait_success(&relay.sandbox, FEED, "watching", 1)?;
    relay.source("stocked");
    relay.emit("stock-restored")?;
    let latest = wait_success(&relay.sandbox, FEED, "watching", 2)?;
    assert_eq!(latest["latest_change"]["attempt"], 2);
    let idle = inspect(&relay.sandbox, &["show", CHECK])?;
    assert_eq!(idle["state"], "paused");
    assert_eq!(idle["attempts"], 0);
    relay.counts(2, 0);
    stop(daemon);

    // Acknowledging a notification does not consume the follower's event.
    let alerts = inspect(&relay.sandbox, &["inbox"])?;
    assert_eq!(alerts.as_array().unwrap().len(), 2);
    let ack = inspect(&relay.sandbox, &["ack", FEED, "2"])?;
    assert_eq!(ack["acknowledged_through"], 2);
    assert_eq!(inspect(&relay.sandbox, &["inbox"])?, json!([]));
    relay.configure(&original)?;
    let daemon = start(&relay.sandbox, &relay.bin)?;
    let checked = wait_success(&relay.sandbox, CHECK, "watching", 1)?;
    assert_eq!(
        checked["history"][0]["attempt"]["event"],
        json!({"change":2})
    );
    assert_eq!(
        checked["app"]["state"],
        json!({"source_attempt":2,"status":"ready"})
    );
    relay.counts(2, 1);
    stop(daemon);

    // A new signal proves polling resumed. The same finding must not
    // deliver the previous batch again or recreate the dismissed alert.
    relay.source("stocked");
    relay.emit("still-stocked")?;
    let daemon = start(&relay.sandbox, &relay.bin)?;
    let unchanged = wait_success(&relay.sandbox, FEED, "watching", 3)?;
    assert_eq!(unchanged["history"][0]["changed"], 0);
    let restored = inspect(&relay.sandbox, &["show", CHECK])?;
    assert_eq!(restored["history"], checked["history"]);
    assert_eq!(inspect(&relay.sandbox, &["inbox"])?, json!([]));
    relay.counts(3, 1);
    stop(daemon);
    Ok(())
}

#[test]
#[ignore = "requires NUO_TEST_EVENTS_EXT"]
fn two_followers_keep_independent_consumption_cursors() -> Result<()> {
    let _serial = crate::support::serial();
    let relay = Relay::new()?;
    let original = relay.config()?;
    let (_, follower) = original.rsplit_once("[[schedules]]").unwrap();
    let second = follower.replace(CHECK, "second-counter");
    let both = format!("{original}\n[[schedules]]{second}");
    relay.configure(&both.replace(
        "id=\"second-counter\"",
        "id=\"second-counter\"\nenabled=false",
    ))?;
    relay.emit("one-change")?;
    let daemon = start(&relay.sandbox, &relay.bin)?;
    let first = wait_success(&relay.sandbox, CHECK, "watching", 1)?;
    relay.counts(1, 1);
    stop(daemon);

    relay.configure(&both)?;
    let daemon = start(&relay.sandbox, &relay.bin)?;
    let other = wait_success(&relay.sandbox, "second-counter", "watching", 1)?;
    assert_eq!(other["app"]["state"], first["app"]["state"]);
    assert_eq!(other["history"][0]["attempt"]["event"], json!({"change":1}));
    relay.source("stocked");
    relay.emit("next-change")?;
    for id in [CHECK, "second-counter"] {
        let next = wait_success(&relay.sandbox, id, "watching", 2)?;
        assert_eq!(next["history"][0]["attempt"]["event"], json!({"change":2}));
        assert_eq!(next["history"][1]["attempt"]["event"], json!({"change":1}));
        assert_eq!(next["app"]["tasks"], 2);
    }
    relay.counts(2, 4);
    stop(daemon);
    Ok(())
}
