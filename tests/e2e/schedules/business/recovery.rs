//! Each invocation opens the host journal afresh. Query the simulated peer
//! separately so a local state transition alone cannot prove delivery.
use super::orders::{adapter, database, lookup, preview, run};
use super::*;
use crate::support::{ChildGuard, eventually};

const FAULT: &str = "NUO_ORDER_DEMO_FAULT";

fn approved() -> Result<(Desk, ChildGuard, String)> {
    let (desk, daemon) = Desk::launch()?;
    desk.submit("PO-000017", "A1", "3")?;
    let id = preview(&desk)?;
    Ok((desk, daemon, id))
}

fn receipt(value: &Value, id: &str, state: &str) {
    assert_eq!(value["state"], state, "{value}");
    assert_eq!(value["id"], id);
    assert_eq!(
        value["order"],
        json!({"reference":"PO-000017","sku":"A1","units":3})
    );
}

fn fault(desk: &Desk, op: &str, id: &str, mode: &str) -> Result<()> {
    let result = adapter(desk, &[op, id]).env(FAULT, mode).output()?;
    assert!(
        !result.status.success(),
        "{op} unexpectedly succeeded in {mode} mode"
    );
    receipt(&run(desk, &["status", id])?, id, "uncertain");
    Ok(())
}

fn blocked(desk: &Desk, id: &str) -> Result<()> {
    for args in [
        &["apply", id][..],
        &["revoke", id],
        &["preview", PLAN, &desk.digest],
    ] {
        let result = adapter(desk, args).output()?;
        assert!(!result.status.success(), "uncertain write allowed {args:?}");
    }
    receipt(&run(desk, &["status", id])?, id, "uncertain");
    Ok(())
}

#[test]
#[ignore = "requires NUO_TEST_BUSINESS_EXT"]
fn killed_adapter_recovers_the_original_order_without_redelivery() -> Result<()> {
    let _serial = crate::support::serial();
    let (desk, daemon, id) = approved()?;
    let mut writer = ChildGuard::new(
        adapter(&desk, &["apply", &id])
            .env(FAULT, "hold-ack")
            .spawn()?,
    );
    // The peer publishes this ID only after committing and closing SQLite.
    // Keep the reply withheld until the host dies and closes its input pipe.
    let accepted = database(&desk).with_file_name("accepted");
    eventually(Duration::from_secs(15), || {
        std::fs::read_to_string(&accepted)
            .ok()
            .filter(|key| key == &id)
    })?;
    assert!(writer.try_wait()?.is_none());
    drop(writer);
    stop(daemon);
    let daemon = start(&desk.sandbox, &desk.bin)?;
    receipt(&lookup(&desk, &id)?, &id, "applied");
    blocked(&desk, &id)?;
    let before = std::fs::read(database(&desk))?;
    receipt(&run(&desk, &["reconcile", &id])?, &id, "applied");
    assert!(!adapter(&desk, &["apply", &id]).output()?.status.success());
    receipt(&run(&desk, &["status", &id])?, &id, "applied");
    assert_eq!(std::fs::read(database(&desk))?, before);
    stop(daemon);
    Ok(())
}

#[test]
#[ignore = "requires NUO_TEST_BUSINESS_EXT"]
fn wrong_receipt_and_failed_lookup_cannot_settle_an_order() -> Result<()> {
    let _serial = crate::support::serial();
    let (desk, daemon, id) = approved()?;
    fault(&desk, "apply", &id, "bad-receipt")?;
    receipt(&lookup(&desk, &id)?, &id, "applied");
    fault(&desk, "reconcile", &id, "offline")?;
    blocked(&desk, &id)?;
    receipt(&run(&desk, &["reconcile", &id])?, &id, "applied");
    receipt(&run(&desk, &["status", &id])?, &id, "applied");
    stop(daemon);
    Ok(())
}

#[test]
#[ignore = "requires NUO_TEST_BUSINESS_EXT"]
fn missing_target_evidence_keeps_the_original_claim_uncertain() -> Result<()> {
    let _serial = crate::support::serial();
    let (desk, daemon, id) = approved()?;
    fault(&desk, "apply", &id, "offline")?;
    assert_eq!(lookup(&desk, &id)?, json!({"state":"unknown"}));
    receipt(&run(&desk, &["reconcile", &id])?, &id, "uncertain");
    blocked(&desk, &id)?;
    // A read-only lookup must not create a database just to prove absence.
    assert!(!database(&desk).exists());
    stop(daemon);
    Ok(())
}

#[test]
#[ignore = "requires NUO_TEST_BUSINESS_EXT"]
fn definitive_decline_requires_a_fresh_approval_and_operation_id() -> Result<()> {
    let _serial = crate::support::serial();
    let (desk, daemon, id) = approved()?;
    fault(&desk, "apply", &id, "decline")?;
    receipt(&lookup(&desk, &id)?, &id, "not_applied");
    blocked(&desk, &id)?;
    receipt(&run(&desk, &["reconcile", &id])?, &id, "not_applied");
    assert!(!adapter(&desk, &["apply", &id]).output()?.status.success());
    let new = preview(&desk)?;
    assert_ne!(new, id);
    receipt(&run(&desk, &["apply", &new])?, &new, "applied");
    receipt(&lookup(&desk, &new)?, &new, "applied");
    receipt(&lookup(&desk, &id)?, &id, "not_applied");
    assert!(!adapter(&desk, &["apply", &id]).output()?.status.success());
    stop(daemon);
    Ok(())
}

#[test]
#[ignore = "requires NUO_TEST_BUSINESS_EXT"]
fn lost_reply_can_be_reconciled_after_plan_removal() -> Result<()> {
    let _serial = crate::support::serial();
    let (desk, daemon, id) = approved()?;
    fault(&desk, "apply", &id, "lost-ack")?;
    stop(daemon);
    desk.sandbox
        .write_file(&desk.sandbox.config_dir().join("server.toml"), "")?;
    receipt(&lookup(&desk, &id)?, &id, "applied");
    let before = std::fs::read(database(&desk))?;
    for _ in 0..2 {
        receipt(&run(&desk, &["reconcile", &id])?, &id, "applied");
    }
    assert!(!adapter(&desk, &["apply", &id]).output()?.status.success());
    assert_eq!(std::fs::read(database(&desk))?, before);
    Ok(())
}

#[test]
#[ignore = "requires NUO_TEST_BUSINESS_EXT"]
fn altered_snapshot_cannot_redirect_submission_or_settle_a_claim() -> Result<()> {
    let _serial = crate::support::serial();
    let (desk, daemon, id) = approved()?;
    let file = database(&desk).with_file_name(format!("draft-{id}.json"));
    let original = std::fs::read(&file)?;
    let mut changed: Value = serde_json::from_slice(&original)?;
    changed["order"]["units"] = json!(50);
    let reject = |op: &str| -> Result<()> {
        std::fs::write(&file, serde_json::to_vec(&changed)?)?;
        let out = adapter(&desk, &[op, &id]).output()?;
        assert!(!out.status.success());
        assert!(String::from_utf8_lossy(&out.stderr).contains("draft does not match"));
        std::fs::write(&file, &original)?;
        Ok(())
    };
    reject("apply")?;
    assert!(!database(&desk).exists());
    receipt(&run(&desk, &["status", &id])?, &id, "pending");
    fault(&desk, "apply", &id, "lost-ack")?;
    reject("reconcile")?;
    receipt(&run(&desk, &["status", &id])?, &id, "uncertain");
    receipt(&run(&desk, &["reconcile", &id])?, &id, "applied");
    stop(daemon);
    Ok(())
}
