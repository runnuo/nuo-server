//! Rolling, independently restorable journal trees.
//!
//! A cut is consistent per session. Capture the durable prefix of each
//! append-only segment under the journal gate, then release it before doing
//! any copying or comparison. A concurrent rotation is harmless. If a
//! checkpoint or deletion unlinks a captured segment, retry that session.
//!
//! Only published backup generations may share files. Never hard-link a live
//! segment, including one that happens to be idle during maintenance.

use super::{BackupManager, JOURNAL_BACKUP_PREFIX};
use crate::fs_privacy::{ensure_private_dir, restrict_private_file};
use std::fs::{self, File};
use std::io::{self, Read, Seek};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

impl BackupManager {
    /// Publish one journal tree and retain the newest `retention_limit`
    /// generations (zero means unlimited). Restore by copying to a fresh
    /// directory, since identical files in different backups may share inodes.
    /// An absent or empty journal never displaces a recovery point.
    pub fn create_journal_snapshot(
        &self,
        journal_root: &Path,
        retention_limit: usize,
    ) -> Result<Option<PathBuf>, String> {
        self.create_journal_snapshot_with_pruned(journal_root, retention_limit)
            .map(|(path, _)| path)
    }

    pub(crate) fn create_journal_snapshot_with_pruned(
        &self,
        journal_root: &Path,
        retention_limit: usize,
    ) -> Result<(Option<PathBuf>, usize), String> {
        if !journal_root.try_exists().map_err(|e| e.to_string())? {
            return Ok((None, 0));
        }
        if self.backups_dir.starts_with(journal_root) {
            return Err("backups must be stored outside the journal".into());
        }
        let entries = durable_entries(journal_root)
            .map_err(|e| format!("cannot enumerate journal {}: {e}", journal_root.display()))?;
        if entries.is_empty() {
            return Ok((None, 0));
        }

        let _lease = self.journal_backup_lease()?;
        let snapshots = self.list_journal_snapshots()?;
        let previous = snapshots.first();
        // Keep publication order even within one clock tick or after a
        // backwards clock adjustment. Never prune the just-published copy.
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        let stamp = match previous.and_then(|p| snapshot_timestamp(p)) {
            Some(last) if last >= now => {
                last.checked_add(1).ok_or("snapshot timestamp overflow")?
            }
            _ => now,
        };
        let name = format!(
            "{JOURNAL_BACKUP_PREFIX}{stamp}_{}.v2",
            uuid::Uuid::new_v4().simple()
        );
        let target = self.backups_dir.join(&name);
        let staging = self.backups_dir.join(format!(".tmp_{name}"));

        // Unversioned generations could still be linked to live checkpoints.
        let prior = previous.filter(|p| p.extension().is_some_and(|ext| ext == "v2"));
        let publish = || -> io::Result<bool> {
            ensure_private_dir(&staging)?;
            let mut any_files = false;
            for entry in entries {
                let dest = staging.join(entry.file_name());
                let old = prior.map(|p| p.join(entry.file_name()));
                if entry.file_type()?.is_dir() {
                    any_files |= snapshot_session(&entry.path(), &dest, old.as_deref())?;
                } else {
                    copy_file(File::open(entry.path())?, None, &dest, old.as_deref())?;
                    any_files = true;
                }
            }
            if any_files {
                sync_dir(&staging)?;
                fs::rename(&staging, &target)?;
                sync_dir(&self.backups_dir)?;
            }
            Ok(any_files)
        };
        match publish() {
            Ok(true) => {}
            result => {
                let _ = fs::remove_dir_all(&staging);
                return result.map(|_| (None, 0)).map_err(|e| {
                    format!("could not publish journal backup {}: {e}", target.display())
                });
            }
        }
        let pruned = self.prune_journal_snapshots(retention_limit)?;
        Ok((Some(target), pruned))
    }

    /// List only managed, published journal generations, newest first.
    pub fn list_journal_snapshots(&self) -> Result<Vec<PathBuf>, String> {
        let mut snapshots = Vec::new();
        let entries = match fs::read_dir(&self.backups_dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e.to_string()),
        };
        for entry in entries {
            let entry = entry.map_err(|e| e.to_string())?;
            if entry.file_type().map_err(|e| e.to_string())?.is_dir()
                && let Some(stamp) = snapshot_timestamp(&entry.path())
            {
                snapshots.push((stamp, entry.path()));
            }
        }
        snapshots.sort_unstable_by(|a, b| b.cmp(a));
        Ok(snapshots.into_iter().map(|(_, path)| path).collect())
    }

    /// Prune published journal generations under the same lease as publication.
    pub fn prune_excess_journal_snapshots(&self, retention_limit: usize) -> Result<usize, String> {
        if retention_limit == 0 || !self.backups_dir.try_exists().map_err(|e| e.to_string())? {
            return Ok(0);
        }
        let _lease = self.journal_backup_lease()?;
        self.prune_journal_snapshots(retention_limit)
    }

    fn journal_backup_lease(&self) -> Result<crate::lock::ProcessLock, String> {
        let lock = self.backups_dir.join(".journal.lock");
        if self.backups_dir.is_symlink() || lock.is_symlink() {
            return Err("refusing a symlinked backup directory or lease".into());
        }
        ensure_private_dir(&self.backups_dir).map_err(|e| e.to_string())?;
        let lease = crate::lock::ProcessLock::acquire(&lock)?;
        // Unpublished trees left by a crash are safe to reclaim only while
        // no other backup or prune can be staging a generation.
        for entry in fs::read_dir(&self.backups_dir).map_err(|e| e.to_string())? {
            let entry = entry.map_err(|e| e.to_string())?;
            if entry.file_type().map_err(|e| e.to_string())?.is_dir()
                && let Some(name) = entry
                    .file_name()
                    .to_str()
                    .and_then(|n| n.strip_prefix(".tmp_"))
                && snapshot_timestamp(Path::new(name)).is_some()
            {
                fs::remove_dir_all(entry.path()).map_err(|e| e.to_string())?;
            }
        }
        Ok(lease)
    }

    fn prune_journal_snapshots(&self, retention_limit: usize) -> Result<usize, String> {
        if retention_limit == 0 {
            return Ok(0);
        }
        let mut count = 0;
        for path in self
            .list_journal_snapshots()?
            .into_iter()
            .skip(retention_limit)
        {
            // An interrupted recursive removal must never be listed as a
            // published generation.
            let staging = self.backups_dir.join(format!(
                ".tmp_{}",
                path.file_name().unwrap_or_default().to_string_lossy()
            ));
            fs::rename(&path, &staging).map_err(|e| e.to_string())?;
            sync_dir(&self.backups_dir).map_err(|e| e.to_string())?;
            fs::remove_dir_all(&staging).map_err(|e| e.to_string())?;
            count += 1;
        }
        Ok(count)
    }
}

fn snapshot_timestamp(path: &Path) -> Option<u64> {
    let (stamp, id) = path
        .file_name()?
        .to_str()?
        .strip_prefix(JOURNAL_BACKUP_PREFIX)?
        .split_once('_')?;
    let (id, width) = match id.strip_suffix(".v2") {
        Some(id) => (id, 32),
        None => (id, 8),
    };
    if id.len() != width || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    stamp.parse().ok()
}

fn durable_entries(dir: &Path) -> io::Result<Vec<fs::DirEntry>> {
    if !fs::symlink_metadata(dir)?.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("expected a journal directory at {}", dir.display()),
        ));
    }
    let mut entries = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let text = name.to_string_lossy();
        if text.starts_with(".tmp") || text.ends_with(".tmp") {
            continue;
        }
        let kind = entry.file_type()?;
        if !kind.is_dir() && !kind.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unsupported journal entry {}", entry.path().display()),
            ));
        }
        entries.push(entry);
    }
    Ok(entries)
}

struct CapturedFile {
    path: PathBuf,
    prefix: Option<u64>,
    pinned: Option<File>,
}

fn capture(dir: &Path) -> io::Result<Vec<CapturedFile>> {
    let mut entries = durable_entries(dir)?;
    if let Some(marker) = entries.iter().position(|e| e.file_name() == "DELETED") {
        // A crash may leave obsolete bodies under the tombstone.
        entries = vec![entries.swap_remove(marker)];
    }
    // A legacy checkpoint may be upgraded at the same sequence. Pin only
    // the newest checkpoint, never one descriptor per journal segment.
    let newest = entries
        .iter()
        .map(|e| e.file_name())
        .filter(|name| name.to_string_lossy().starts_with("snap-"))
        .max();
    let mut files = Vec::with_capacity(entries.len());
    for entry in entries {
        let path = entry.path();
        let name = entry.file_name();
        if !entry.file_type()?.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unexpected directory in journal {}", path.display()),
            ));
        }
        let prefix = name
            .to_string_lossy()
            .starts_with("seg-")
            .then(|| entry.metadata().map(|m| m.len()))
            .transpose()?;
        let pinned = (newest.as_ref() == Some(&name))
            .then(|| File::open(&path))
            .transpose()?;
        files.push(CapturedFile {
            path,
            prefix,
            pinned,
        });
    }
    Ok(files)
}

fn write_cut(files: Vec<CapturedFile>, dest: &Path, prior: Option<&Path>) -> io::Result<bool> {
    if files.is_empty() {
        return Ok(false);
    }
    ensure_private_dir(dest)?;
    let prior = prior.filter(|p| p.symlink_metadata().is_ok_and(|meta| meta.is_dir()));
    for item in files {
        let file = match item.pinned {
            Some(file) => file,
            None => File::open(&item.path)?,
        };
        let name = item.path.file_name().unwrap_or_default();
        let old = prior.map(|p| p.join(name));
        copy_file(file, item.prefix, &dest.join(name), old.as_deref())?;
    }
    sync_dir(dest)?;
    Ok(true)
}

fn snapshot_session(dir: &Path, dest: &Path, prior: Option<&Path>) -> io::Result<bool> {
    let attempt = || {
        let files = crate::journal::with_stable_session(dir, || capture(dir))?;
        write_cut(files, dest, prior)
    };
    // This runs on a blocking maintenance worker. Give an in-flight append
    // time to finish without holding any journal lock or waiting indefinitely.
    for delay_ms in [2, 10, 50, 250] {
        match attempt() {
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(delay_ms));
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::UnexpectedEof
                ) =>
            {
                if dest.try_exists()? {
                    fs::remove_dir_all(dest)?;
                }
            }
            result => return result,
        }
    }
    attempt()
}

fn copy_file(mut file: File, len: Option<u64>, dest: &Path, old: Option<&Path>) -> io::Result<()> {
    let size = match len {
        Some(len) => len,
        None => file.metadata()?.len(),
    };
    if let Some(old) = old
        && identical(&mut file, size, old).unwrap_or(false)
        && fs::hard_link(old, dest).is_ok()
    {
        return Ok(());
    }
    file.rewind()?;
    let mut out = File::create_new(dest)?;
    restrict_private_file(dest);
    if io::copy(&mut file.take(size), &mut out)? != size {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    out.sync_all()
}

/// File name, length and timestamps are insufficient evidence for sharing:
/// the source could be a replacement or the old backup could be damaged.
fn identical(src: &mut File, len: u64, prior: &Path) -> io::Result<bool> {
    let meta = fs::symlink_metadata(prior)?;
    if !meta.is_file() || meta.len() != len {
        return Ok(false);
    }
    let mut old = File::open(prior)?;
    let mut left = [0u8; 32 * 1024];
    let mut right = [0u8; 32 * 1024];
    let mut remaining = len;
    while remaining > 0 {
        let take = remaining.min(left.len() as u64) as usize;
        src.read_exact(&mut left[..take])?;
        old.read_exact(&mut right[..take])?;
        if left[..take] != right[..take] {
            return Ok(false);
        }
        remaining -= take as u64;
    }
    Ok(true)
}

fn sync_dir(_dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    File::open(_dir)?.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests;
