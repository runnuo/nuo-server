//! The original attempt retains its deadline, authorization and spending
//! limits across process boundaries, including the second owner decision.
use super::*;
use jiff::Timestamp;

fn stopped(row: &Value, reason: &str) {
    assert!(row["app"]["state"].is_null(), "{row}");
    assert!(row["app"]["wait"].is_null(), "{row}");
    assert_eq!(row["history"].as_array().unwrap().len(), 1, "{row}");
    assert_eq!(row["history"][0]["attempt"]["number"], 1);
    assert_eq!(row["history"][0]["detail"], reason);
}

#[test]
#[ignore = "requires NUO_TEST_AUTONOMY_EXT"]
fn final_review_expires_while_the_daemon_is_offline() -> Result<()> {
    let _serial = crate::support::serial();
    let watch = Watch::new(4, 28)?;
    let daemon = start(&watch.sandbox, &watch.bin)?;
    let wait = watch.request_follow_up()?;
    let token = watch.preview(&wait, "Keep")?;
    let expires: Timestamp = serde_json::from_value(wait["expires_at"].clone())?;
    drop(daemon);

    // Cross the saved deadline with no worker running to expire the wait.
    let remaining = Duration::try_from(expires.duration_since(Timestamp::now()))?;
    assert!(remaining <= Duration::from_secs(4));
    std::thread::sleep(remaining);
    let daemon = start(&watch.sandbox, &watch.bin)?;
    watch.reject(&wait, "Keep", &token)?;
    let row = watch.finish("timed_out", 2)?;
    stopped(&row, "Workflow question expired");
    stop(daemon);
    Ok(())
}

#[test]
#[ignore = "requires NUO_TEST_AUTONOMY_EXT"]
fn restoring_dispatch_authority_cannot_revive_a_cancelled_recheck() -> Result<()> {
    let _serial = crate::support::serial();
    let watch = Watch::new(300, 28)?;
    let daemon = start(&watch.sandbox, &watch.bin)?;
    let wait = watch.question(1)?;
    let token = watch.preview(&wait, "Recheck")?;
    drop(daemon);

    let path = watch.sandbox.config_dir().join("server.toml");
    let original = std::fs::read_to_string(&path)?;
    let revoked = original.replace(r#"spawn=["explore"]"#, "spawn=[]");
    assert_ne!(revoked, original);
    watch.sandbox.write_file(&path, revoked)?;
    let daemon = start(&watch.sandbox, &watch.bin)?;
    let row = watch.finish("cancelled", 1)?;
    stopped(&row, "Workflow question revoked");
    stop(daemon);

    watch.sandbox.write_file(&path, original)?;
    let daemon = start(&watch.sandbox, &watch.bin)?;
    watch.reject(&wait, "Recheck", &token)?;
    let restored = watch.finish("cancelled", 1)?;
    assert_eq!(restored["history"], row["history"]);
    assert_eq!(restored["app"], row["app"]);
    stop(daemon);
    Ok(())
}

#[test]
#[ignore = "requires NUO_TEST_AUTONOMY_EXT"]
fn settled_baseline_cost_blocks_an_unfunded_recheck_after_restart() -> Result<()> {
    let _serial = crate::support::serial();
    let watch = Watch::new(300, 14)?;
    let daemon = start(&watch.sandbox, &watch.bin)?;
    let wait = watch.question(1)?;
    drop(daemon);

    let daemon = start(&watch.sandbox, &watch.bin)?;
    assert_eq!(watch.question(1)?, wait);
    let token = watch.preview(&wait, "Recheck")?;
    watch.answer(&wait, "Recheck", &token)?;
    let row = watch.finish("failed", 1)?;
    stopped(&row, "Application budget exhausted or incomplete");
    watch.reject(&wait, "Recheck", &token)?;
    stop(daemon);
    Ok(())
}

#[test]
#[ignore = "requires NUO_TEST_AUTONOMY_EXT"]
fn expanding_the_task_limit_invalidates_the_pending_final_review() -> Result<()> {
    let _serial = crate::support::serial();
    let watch = Watch::new(300, 28)?;
    let daemon = start(&watch.sandbox, &watch.bin)?;
    let wait = watch.request_follow_up()?;
    let token = watch.preview(&wait, "Keep")?;
    drop(daemon);

    // A more permissive plan still changes the context of this decision.
    let path = watch.sandbox.config_dir().join("server.toml");
    let original = std::fs::read_to_string(&path)?;
    let revised = original.replace("max_tasks=2", "max_tasks=3");
    assert_ne!(revised, original);
    watch.sandbox.write_file(&path, revised)?;
    let daemon = start(&watch.sandbox, &watch.bin)?;
    watch.reject(&wait, "Keep", &token)?;
    let row = watch.finish("cancelled", 2)?;
    stopped(&row, "Workflow question revoked");
    stop(daemon);
    Ok(())
}
