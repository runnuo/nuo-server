//! Root E2E entry.
//!
//! Real process, real IPC, isolated `NUO_HOME`, hermetic mock provider. The
//! binary always comes from `crate::support::binary_path`, which resolves the
//! nextest `e2e` setup script's `NUO_TEST_BIN` or a **freshness-verified**
//! binary beside this test executable. Both entries are the same
//! suite; the runner only decides how the binary is produced.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, unsafe_code)]

mod coding;
mod collaboration;
mod computer;
mod conversation;
mod data_plugins;
mod db_migration;
mod headless_roundtrip;
mod knowledge;
mod marketplace;
mod mcp;
mod media;
mod memory_lifecycle;
mod plugin;
mod schedules;
mod server_spawn;
mod smoke;
mod support;
mod voice;

use crate::support::{ChildGuard, Sandbox};
use std::time::{Duration, Instant};

fn server_binary() -> std::path::PathBuf {
    if let Some(path) = std::env::var_os("NUO_TEST_SERVER_BIN") {
        return path.into();
    }
    std::env::current_exe()
        .unwrap()
        .ancestors()
        .skip(1)
        .map(|dir| dir.join("nuo-server"))
        .find(|p| p.is_file())
        .expect("build the standalone host with cargo build -p nuo-server")
}

fn start(sandbox: &Sandbox, cli: &std::path::Path) -> crate::support::Result<ChildGuard> {
    let mut child = sandbox.spawn_server_fg(&server_binary())?;
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline {
        if let Some(status) = child.try_wait()? {
            return Err(format!("server exited before readiness: {status}").into());
        }
        if sandbox.discovery_path().is_file()
            && sandbox
                .command(cli)
                .args(["status", "--check", "--json"])
                .output()?
                .status
                .success()
        {
            return Ok(child);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Err("sandbox server readiness deadline exceeded".into())
}

fn stop(mut child: ChildGuard) {
    // SAFETY: this is our own unreaped child, never a PID read from discovery.
    assert_eq!(
        unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGTERM) },
        0
    );
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            assert!(status.success(), "server exited with {status}");
            return;
        }
        assert!(Instant::now() < deadline, "server did not drain");
        std::thread::sleep(Duration::from_millis(25));
    }
}
