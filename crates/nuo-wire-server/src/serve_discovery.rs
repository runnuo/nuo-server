//! Server-only publication and lease management.

pub use nuo_host::discovery::{
    Discovery, default_local_endpoint, global_discovery_path, global_lock_path, instance_dir, read,
    read_at,
};
use std::path::{Path, PathBuf};
/// RAII guard over the global discovery record: `Drop` removes the file, so
/// *every* exit path — graceful drain, forced escalation, a panic unwinding
/// through daemon shutdown — leaves the record deleted. The graceful path
/// removes it explicitly (and earlier: pulling the advertisement is the
/// *first* drain step so no new client discovers a draining server), at
/// which point the guard's own removal is a no-op.
#[must_use = "dropping the lease removes the discovery record"]
pub struct DiscoveryLease {
    path: Option<PathBuf>,
    pid: u32,
    process_birth_token: Option<u64>,
}

impl DiscoveryLease {
    /// Wrap an already-written record. `None` (write failed) still yields a
    /// guard — a no-op one — so callers need no branching.
    pub fn new(path: Option<PathBuf>, pid: u32, process_birth_token: Option<u64>) -> Self {
        Self {
            path,
            pid,
            process_birth_token,
        }
    }

    /// Remove the record now (the explicit early step of a graceful drain).
    pub fn release(&mut self) {
        if let Some(path) = self.path.take() {
            remove_if_matching_process(&path, self.pid, self.process_birth_token);
        }
    }
}

impl Drop for DiscoveryLease {
    fn drop(&mut self) {
        self.release();
    }
}

#[cfg(test)]
mod lease_tests {
    use super::*;

    #[test]
    fn drop_removes_the_record_and_double_release_is_a_noop() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("server.json");
        nuo_host::fsutil::atomic_write_json(
            &path,
            &Discovery {
                pid: 1,
                version: env!("CARGO_PKG_VERSION").into(),
                process_birth_token: None,
                port: 2,
                token: None,
                started_at: 3,
                local_endpoint: None,
                grace_secs: None,
                protocol: nuo_protocol::PROTOCOL_VERSION,
            },
        )
        .unwrap();
        let mut lease = DiscoveryLease::new(Some(path.clone()), 1, None);
        lease.release(); // explicit early removal
        assert!(!path.exists());
        drop(lease); // Drop's own removal must tolerate the missing file
    }

    #[test]
    fn drop_alone_removes_the_record() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("server.json");
        nuo_host::fsutil::atomic_write_json(
            &path,
            &Discovery {
                pid: 42,
                version: env!("CARGO_PKG_VERSION").into(),
                process_birth_token: None,
                port: 2,
                token: None,
                started_at: 3,
                local_endpoint: None,
                grace_secs: None,
                protocol: nuo_protocol::PROTOCOL_VERSION,
            },
        )
        .unwrap();
        drop(DiscoveryLease::new(Some(path.clone()), 42, None));
        assert!(!path.exists(), "Drop must remove the record");
    }

    #[test]
    fn drop_does_not_remove_newer_server_record() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("server.json");
        nuo_host::fsutil::atomic_write_json(
            &path,
            &Discovery {
                pid: 99,
                version: env!("CARGO_PKG_VERSION").into(),
                process_birth_token: None,
                port: 2,
                token: None,
                started_at: 3,
                local_endpoint: None,
                grace_secs: None,
                protocol: nuo_protocol::PROTOCOL_VERSION,
            },
        )
        .unwrap();
        // Lease from older server PID 42 dropped while path contains PID 99
        drop(DiscoveryLease::new(Some(path.clone()), 42, None));
        assert!(path.exists(), "Drop must NOT remove newer server's record");
    }
}

/// Write the unified server's global discovery record. Atomic.
pub fn write_global(record: &Discovery) -> Result<PathBuf, String> {
    let path = global_discovery_path();
    write_to(&path, record)?;
    Ok(path)
}

/// Best-effort removal by the publisher on clean shutdown.
/// A missing file is not an error.
pub fn remove(path: &Path) {
    if let Err(error) = std::fs::remove_file(path)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(
            ?error,
            path = %path.display(),
            "serve discovery: could not remove discovery file"
        );
    }
}

/// Remove `path` only if the record matches both the expected PID and, when
/// known, its process creation token. This remains safe across PID reuse.
pub fn remove_if_matching_process(
    path: &Path,
    expected_pid: u32,
    expected_birth_token: Option<u64>,
) {
    let Some(record) = read_at(path) else { return };
    if record.pid != expected_pid
        || expected_birth_token.is_some_and(|t| record.process_birth_token != Some(t))
    {
        return;
    }
    remove(path);
}

/// Atomic write of one record to an explicit path.
fn write_to(path: &Path, record: &Discovery) -> Result<(), String> {
    nuo_host::fsutil::atomic_write_json(path, record)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_record() -> Discovery {
        Discovery {
            pid: 4242,
            process_birth_token: None,
            port: 39871,
            token: Some("deadbeef".to_string()),
            started_at: 1_755_000_000,
            local_endpoint: None,
            version: "0.30.2".to_string(),
            grace_secs: None,
            protocol: nuo_protocol::PROTOCOL_VERSION,
        }
    }

    #[test]
    fn write_then_read_roundtrips_and_creates_serve_subdir() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("serve").join("abc123.json");
        let record = sample_record();
        write_to(&path, &record).unwrap();
        assert!(path.exists(), "record file must exist after write");
        let bytes = std::fs::read(&path).unwrap();
        let parsed: Discovery = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(parsed, record);
    }

    #[test]
    fn lease_preserves_unreadable_or_reused_pid_record() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("server.json");
        let mut record = sample_record();
        record.process_birth_token = Some(42);
        write_to(&path, &record).unwrap();
        remove_if_matching_process(&path, record.pid, Some(41));
        assert_eq!(read_at(&path), Some(record.clone()));
        std::fs::write(&path, b"corrupt").unwrap();
        remove_if_matching_process(&path, record.pid, Some(42));
        assert!(path.exists());
    }

    #[test]
    fn remove_deletes_and_tolerates_missing() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("serve.json");
        // Missing file: best-effort, must not panic.
        remove(&path);
        write_to(&path, &sample_record()).unwrap();
        remove(&path);
        assert!(!path.exists(), "record file must be gone after remove");
    }
}
