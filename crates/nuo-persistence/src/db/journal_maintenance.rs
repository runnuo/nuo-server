//! Capacity is measured in logical bytes. Hard links, filesystem snapshots
//! and copy-on-write extents make physical savings filesystem-specific.

use super::{PersistenceHandle, backup::BackupManager, database_identity};
use crate::{journal, thread::journal_root};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;

#[derive(Debug, Default, Serialize, Deserialize, PartialEq, Eq, Clone)]
pub struct JournalUsage {
    pub present: bool,
    pub segment_files: usize,
    pub segment_bytes: u64,
    pub checkpoint_bytes: u64,
    pub auxiliary_bytes: u64,
}

impl JournalUsage {
    pub fn logical_bytes(&self) -> u64 {
        self.segment_bytes + self.checkpoint_bytes + self.auxiliary_bytes
    }
}

#[derive(Debug, Serialize)]
pub struct JournalStatus {
    pub journal: JournalUsage,
    pub rolling_journal_backups: usize,
    pub rolling_journal_backup_logical_bytes: u64,
}

#[derive(Debug, Default, Serialize, Deserialize, PartialEq, Eq, Clone)]
pub struct JournalMaintenance {
    pub before: JournalUsage,
    pub after: JournalUsage,
    pub compacted_sessions: usize,
    pub failed_sessions: usize,
}

/// Read directory metadata only. A live writer can rotate files during
/// inspection, so measurements are observations, not a consistency check.
fn measure(root: &Path) -> Result<JournalUsage, String> {
    let mut usage = JournalUsage::default();
    if !root.try_exists().map_err(|e| e.to_string())? {
        return Ok(usage);
    }
    usage.present = true;
    let mut pending = vec![root.to_owned()];
    while let Some(dir) = pending.pop() {
        if !dir.symlink_metadata().map_err(|e| e.to_string())?.is_dir() {
            return Err(format!("expected a journal directory at {}", dir.display()));
        }
        for entry in fs::read_dir(&dir).map_err(|e| e.to_string())? {
            let entry = entry.map_err(|e| e.to_string())?;
            let meta = match entry.metadata() {
                Ok(meta) => meta,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e.to_string()),
            };
            if meta.is_dir() {
                pending.push(entry.path());
            } else if meta.is_file() {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                if name.starts_with("seg-") && name.ends_with(".log") {
                    usage.segment_files += 1;
                    usage.segment_bytes += meta.len();
                } else if name.starts_with("snap-") && name.ends_with(".json") {
                    usage.checkpoint_bytes += meta.len();
                } else {
                    usage.auxiliary_bytes += meta.len();
                }
            }
        }
    }
    Ok(usage)
}

/// Inspect the selected instance without creating a database or a writer.
pub fn journal_status(dirs: &nuo_host::paths::Dirs) -> Result<JournalStatus, String> {
    let path = dirs.db_file();
    let db = if path.try_exists().map_err(|e| e.to_string())? {
        database_identity(&path)?
    } else {
        path
    };
    let journal = measure(&journal_root(&db))?;
    let snapshots = BackupManager::new(db.with_extension("backups")).list_journal_snapshots()?;
    let mut bytes = 0;
    for tree in &snapshots {
        bytes += measure(tree)?.logical_bytes();
    }
    Ok(JournalStatus {
        journal,
        rolling_journal_backups: snapshots.len(),
        rolling_journal_backup_logical_bytes: bytes,
    })
}

/// Offline operation. Take the same canonical writer lease as the server,
/// and stamp the format gate before publishing any new checkpoints.
pub fn compact_journals_offline(
    dirs: &nuo_host::paths::Dirs,
) -> Result<JournalMaintenance, String> {
    let path = dirs.db_file();
    if !path.try_exists().map_err(|e| e.to_string())? && !journal_root(&path).is_dir() {
        return Err("no session journal in this instance".into());
    }
    let db = database_identity(&path)?;
    let _lease = nuo_host::lock::ProcessLock::acquire(&db.with_extension("db.owner.lock"))?;
    let root = journal_root(&db);
    if !root.is_dir() {
        return Err("no session journal in this instance".into());
    }
    drop(super::DatabaseEngine::open(&db).map_err(|error| error.to_string())?);
    compact(&root, true)
}

impl PersistenceHandle {
    /// Startup bounds recovery debt without rewriting each small active tail
    /// on every restart. Daily maintenance also seals those tails for backup.
    pub fn compact_journals_blocking(&self) -> Result<JournalMaintenance, String> {
        self.ensure_ready()?;
        compact(&journal_root(self.db_path()), false)
    }
}

pub(super) fn compact(root: &Path, include_tails: bool) -> Result<JournalMaintenance, String> {
    let mut report = JournalMaintenance {
        before: measure(root)?,
        ..Default::default()
    };
    for id in journal::session_ids(root)? {
        let result = (|| {
            let dir = root.join(&id);
            if dir
                .join("DELETED")
                .try_exists()
                .map_err(|e| e.to_string())?
                || (!include_tails && !journal::needs_maintenance(&dir)?)
            {
                return Ok(false);
            }
            let session = journal::SessionJournal::shared(root, &id);
            session.ensure_ready()?;
            session.compact_pending()
        })();
        match result {
            Ok(true) => report.compacted_sessions += 1,
            Ok(false) => {}
            Err(error) => {
                report.failed_sessions += 1;
                tracing::warn!(session = %id, %error, "journal compaction failed");
            }
        }
    }
    report.after = measure(root)?;
    Ok(report)
}

#[cfg(test)]
mod tests;
