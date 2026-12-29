//! An owner can decline further work or discard completed checks. Conflicting
//! answers to one review must settle the original attempt exactly once.
use super::*;
use std::sync::Barrier;

#[test]
#[ignore = "requires NUO_TEST_AUTONOMY_EXT"]
fn stop_and_discard_preserve_only_the_charges_for_completed_checks() -> Result<()> {
    let _serial = crate::support::serial();
    for (tasks, choice, report) in [
        (1, "Stop", "Follow-up skipped"),
        (2, "Discard", "Release checks discarded"),
    ] {
        let watch = Watch::new(300, 28)?;
        let daemon = start(&watch.sandbox, &watch.bin)?;
        let wait = if tasks == 1 {
            watch.question(1)?
        } else {
            watch.request_follow_up()?
        };
        drop(daemon);

        let daemon = start(&watch.sandbox, &watch.bin)?;
        assert_eq!(watch.question(tasks)?, wait);
        let token = watch.preview(&wait, choice)?;
        watch.answer(&wait, choice, &token)?;
        let row = watch.finish("succeeded", tasks)?;
        assert_eq!(row["history"][0]["detail"], report);
        assert!(row["app"]["state"].is_null(), "{row}");
        watch.reject(&wait, choice, &token)?;
        stop(daemon);
    }
    Ok(())
}

#[test]
#[ignore = "requires NUO_TEST_AUTONOMY_EXT"]
fn competing_final_answers_settle_once_and_cannot_replay_after_restart() -> Result<()> {
    let _serial = crate::support::serial();
    let watch = Watch::new(300, 28)?;
    let daemon = start(&watch.sandbox, &watch.bin)?;
    let wait = watch.request_follow_up()?;
    let keep = watch.preview(&wait, "Keep")?;
    let discard = watch.preview(&wait, "Discard")?;
    assert_ne!(keep, discard);

    let ready = Barrier::new(2);
    let (retained, discarded) = std::thread::scope(|scope| {
        let first = scope.spawn(|| {
            ready.wait();
            watch
                .answer(&wait, "Keep", &keep)
                .map_err(|e| e.to_string())
        });
        ready.wait();
        let second = watch.answer(&wait, "Discard", &discard);
        (first.join().unwrap(), second)
    });
    assert_ne!(
        retained.is_ok(),
        discarded.is_ok(),
        "{retained:?} {discarded:?}"
    );
    let row = watch.finish("succeeded", 2)?;
    let (report, state) = if retained.is_ok() {
        (
            "Release checks retained",
            json!({"baseline":"amber","follow_up":"green"}),
        )
    } else {
        ("Release checks discarded", Value::Null)
    };
    assert_eq!(row["history"][0]["detail"], report);
    assert_eq!(row["app"]["state"], state);
    drop(daemon);

    let daemon = start(&watch.sandbox, &watch.bin)?;
    watch.reject(&wait, "Keep", &keep)?;
    watch.reject(&wait, "Discard", &discard)?;
    let restored = watch.finish("succeeded", 2)?;
    assert_eq!(restored["history"], row["history"]);
    assert_eq!(restored["app"], row["app"]);
    stop(daemon);
    Ok(())
}
