//! Exercise the separately trusted order adapter against a local SQLite peer.
use super::*;
use std::{
    io::Write,
    process::{Command, Stdio},
};

pub(super) fn adapter(desk: &Desk, args: &[&str]) -> Command {
    let executable = format!("order_approval{}", std::env::consts::EXE_SUFFIX);
    let mut cmd = desk
        .sandbox
        .command(&desk.root.join("owner").join(executable));
    cmd.env("NUO_ORDER_CLI", &desk.bin)
        .env("NUO_ORDER_SERVER", server_binary())
        .env_remove("NUO_ORDER_DEMO_FAULT")
        .args(args);
    cmd
}

pub(super) fn run(desk: &Desk, args: &[&str]) -> Result<Value> {
    let out = adapter(desk, args).output()?;
    if !out.status.success() {
        return Err(format!("{args:?}: {}", String::from_utf8_lossy(&out.stderr)).into());
    }
    Ok(serde_json::from_slice(&out.stdout)?)
}

pub(super) fn preview(desk: &Desk) -> Result<String> {
    let row = run(desk, &["preview", PLAN, &desk.digest])?;
    assert_eq!(row["state"], "pending");
    assert_eq!(row["revision"], desk.digest);
    assert_eq!(row["session"], desk.session);
    assert_eq!(row["plan"], PLAN);
    assert_eq!(row["attempt"], 1);
    assert_eq!(
        row["order"],
        json!({"reference":"PO-000017","sku":"A1","units":3})
    );
    Ok(row["id"].as_str().ok_or("missing approval ID")?.to_owned())
}

pub(super) fn database(desk: &Desk) -> PathBuf {
    desk.sandbox.data_dir().join("order-demo/orders.sqlite3")
}

pub(super) fn lookup(desk: &Desk, id: &str) -> Result<Value> {
    let mut peer = Command::new("python3")
        .arg("-I")
        .arg(desk.root.join("owner/order_target.py"))
        .arg(database(desk))
        .env_remove("NUO_ORDER_DEMO_FAULT")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    writeln!(
        peer.stdin.take().unwrap(),
        "{}",
        json!({"op":"lookup","id":id})
    )?;
    let reply = peer.wait_with_output()?;
    assert!(reply.status.success());
    Ok(serde_json::from_slice(&reply.stdout)?)
}

#[test]
#[ignore = "requires NUO_TEST_BUSINESS_EXT"]
fn independent_previews_and_concurrent_confirmations_share_one_submission() -> Result<()> {
    let _serial = crate::support::serial();
    let (desk, daemon) = Desk::launch()?;
    assert!(
        !adapter(&desk, &["preview", PLAN, &desk.digest])
            .output()?
            .status
            .success()
    );
    desk.submit("PO-000017", "A1", "3")?;
    let id = std::thread::scope(|scope| -> Result<String> {
        let first = scope.spawn(|| preview(&desk));
        let second = preview(&desk)?;
        assert_eq!(first.join().unwrap()?, second);
        Ok(second)
    })?;
    assert!(!database(&desk).exists());
    let apply = || adapter(&desk, &["apply", &id]).output();
    let first = adapter(&desk, &["apply", &id])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let second = apply()?;
    let first = first.wait_with_output()?;
    assert_ne!(
        first.status.success(),
        second.status.success(),
        "{first:?} {second:?}"
    );
    let winner = if first.status.success() {
        first
    } else {
        second
    };
    let receipt: Value = serde_json::from_slice(&winner.stdout)?;
    assert_eq!(receipt["state"], "applied");
    assert_eq!(receipt["id"], id);
    assert_eq!(
        lookup(&desk, &id)?,
        json!({"state":"applied","id":id,"order":receipt["order"]})
    );
    assert!(!apply()?.status.success());
    assert!(
        !adapter(&desk, &["preview", PLAN, &desk.digest])
            .output()?
            .status
            .success()
    );
    stop(daemon);
    Ok(())
}

#[test]
#[ignore = "requires NUO_TEST_BUSINESS_EXT"]
fn revoked_approval_cannot_submit_or_replace_a_later_decision() -> Result<()> {
    let _serial = crate::support::serial();
    let (desk, daemon) = Desk::launch()?;
    desk.submit("PO-000017", "A1", "3")?;
    let id = preview(&desk)?;
    assert_eq!(run(&desk, &["revoke", &id])?["state"], "revoked");
    assert!(!adapter(&desk, &["apply", &id]).output()?.status.success());
    let fresh = preview(&desk)?;
    assert_ne!(id, fresh);
    assert!(!adapter(&desk, &["apply", &id]).output()?.status.success());
    assert!(
        !adapter(&desk, &["apply", &fresh, "units=50"])
            .output()?
            .status
            .success()
    );
    assert!(!database(&desk).exists());
    assert_eq!(run(&desk, &["apply", &fresh])?["state"], "applied");
    assert_eq!(lookup(&desk, &id)?, json!({"state":"unknown"}));
    assert_eq!(lookup(&desk, &fresh)?["order"]["units"], 3);
    stop(daemon);
    Ok(())
}

#[test]
#[ignore = "requires NUO_TEST_BUSINESS_EXT"]
fn changed_workflow_pin_invalidates_approval_for_a_finished_draft() -> Result<()> {
    let _serial = crate::support::serial();
    let (desk, daemon) = Desk::launch()?;
    desk.submit("PO-000017", "A1", "3")?;
    let id = preview(&desk)?;
    stop(daemon);

    let dir = desk.sandbox.workspace().join("upgrade");
    std::fs::create_dir(&dir)?;
    for file in ["plugin.toml", "example.toml", "app.wasm"] {
        std::fs::copy(desk.root.join("workflow").join(file), dir.join(file))?;
    }
    let manifest = dir.join("plugin.toml");
    let text = std::fs::read_to_string(&manifest)?;
    desk.sandbox
        .write_file(&manifest, text.replace("1.0.0", "1.1.0"))?;
    let installed = Cli::new(&server_binary(), &desk.sandbox)
        .args(["app", "install"])
        .arg(&dir)
        .success()?;
    let metadata: Value = serde_json::from_slice(&installed.stdout)?;
    let next = metadata["sha256"]
        .as_str()
        .ok_or("missing upgraded digest")?;
    assert_ne!(next, desk.digest);
    let config = desk.sandbox.config_dir().join("server.toml");
    let text = std::fs::read_to_string(&config)?;
    desk.sandbox
        .write_file(&config, text.replace(&desk.digest, next))?;
    let daemon = start(&desk.sandbox, &desk.bin)?;
    assert_eq!(desk.view()?["digest"], next);
    let snapshot = super::super::inspect(&desk.sandbox, &["show", PLAN])?;
    assert_eq!(snapshot["app"]["revision"], desk.digest);
    for args in [
        &["apply", &id][..],
        &["preview", PLAN, &desk.digest],
        &["preview", PLAN, next],
    ] {
        assert!(!adapter(&desk, args).output()?.status.success(), "{args:?}");
    }
    assert_eq!(run(&desk, &["status", &id])?["state"], "pending");
    assert!(!database(&desk).exists());
    stop(daemon);
    Ok(())
}
