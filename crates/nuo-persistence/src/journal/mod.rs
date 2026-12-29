//! Per-session append-only journal: the durable source of truth for a session
//!
//! The module is split by concern:
//!
//! - [`frame`] defines the length-prefixed, CRC-protected on-disk unit;
//! - [`lane`] is the group-commit I/O runtime;
//! - [`session`] owns one session's segments, snapshots, and recovery.
//!
//! The SQLite store is a **derived projection** fed after the journal ack.
//! It may lag; it can be rebuilt; it is never on the commit critical path.

mod frame;
mod lane;
mod session;

pub(crate) use session::{SessionJournal, needs_maintenance, with_stable_session};

/// Finish a deletion whose crash window left segment or snapshot bodies under
/// a terminal `DELETED` marker. The marker already decided the outcome, so this
/// only reclaims bytes; it is idempotent and safe to run at bootstrap.
pub(crate) fn sweep_deleted(root: &std::path::Path) {
    if root.is_symlink() {
        return;
    }
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let dir = entry.path();
        if !entry.file_type().is_ok_and(|t| t.is_dir())
            || !dir
                .join("DELETED")
                .symlink_metadata()
                .is_ok_and(|m| m.is_file())
        {
            continue;
        }
        let Ok(files) = std::fs::read_dir(&dir) else {
            continue;
        };
        for file in files.flatten() {
            let name = file.file_name().to_string_lossy().into_owned();
            if name.starts_with("seg-") || name.starts_with("snap-") {
                let _ = std::fs::remove_file(file.path());
            }
        }
    }
}

/// Enumerate session directories without following links. Fail closed on
/// traversal errors so GC never mistakes a partial list for a complete one.
pub(crate) fn session_ids(root: &std::path::Path) -> Result<Vec<String>, String> {
    match root.symlink_metadata() {
        Ok(meta) if meta.is_dir() => {}
        Ok(_) => return Err(format!("invalid journal directory {}", root.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.to_string()),
    }
    let mut ids = Vec::new();
    for entry in std::fs::read_dir(root).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let kind = entry.file_type().map_err(|e| e.to_string())?;
        if kind.is_symlink() {
            return Err(format!(
                "unexpected link in journal {}",
                entry.path().display()
            ));
        }
        if kind.is_dir() && entry.file_name() != "aliases" {
            ids.push(
                entry
                    .file_name()
                    .into_string()
                    .map_err(|_| "invalid journal session name")?,
            );
        }
    }
    Ok(ids)
}
