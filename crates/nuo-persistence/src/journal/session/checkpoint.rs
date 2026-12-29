//! One atomic checkpoint commits the thread and the independent effect ledger
//! at the same journal sequence. A legacy bare ThreadData snapshot covers the
//! dialogue only, so the first upgrade must fold even older effect frames.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};

use nuo_protocol::WorkspaceEffect;
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;

use super::{ThreadData, effect_local_seq, parse_segment_name, parse_snapshot_name, snapshot_name};

#[derive(Default, Deserialize, Serialize)]
pub(super) struct Checkpoint {
    pub seq: u64,
    pub data: Option<ThreadData>,
    pub effects: BTreeMap<i64, WorkspaceEffect>,
    pub max_effect_seq: u32,
    pub last_op: Option<(String, u64)>,
}

#[derive(Deserialize)]
struct Envelope<'a> {
    // Only pre-checkpoint snapshots have a top-level thread identity.
    id: Option<String>,
    journal_version: Option<u32>,
    crc32c: Option<u32>,
    #[serde(borrow)]
    checkpoint: Option<&'a RawValue>,
}

impl Checkpoint {
    pub(super) fn read(path: &Path, key: &str, seq: u64) -> Result<(Self, bool), String> {
        let bytes = fs::read(path).map_err(|e| e.to_string())?;
        let envelope: Envelope<'_> = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
        match envelope {
            Envelope {
                id: Some(id),
                journal_version: None,
                crc32c: None,
                checkpoint: None,
            } if id == key => {
                let data = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
                Ok((
                    Self {
                        seq,
                        data: Some(data),
                        ..Default::default()
                    },
                    true,
                ))
            }
            Envelope {
                id: None,
                journal_version: Some(1),
                crc32c: Some(crc),
                checkpoint: Some(raw),
            } => {
                if crc32c::crc32c(raw.get().as_bytes()) != crc {
                    return Err("journal checkpoint checksum mismatch".into());
                }
                let state: Self = serde_json::from_str(raw.get()).map_err(|e| e.to_string())?;
                if state.seq != seq
                    || state.data.as_ref().is_some_and(|data| data.id != key)
                    || state.effects.iter().any(|(&id, row)| {
                        id != row.id
                            || row.thread_id != key
                            || effect_local_seq(id) > state.max_effect_seq
                    })
                {
                    return Err("journal checkpoint identity mismatch".into());
                }
                Ok((state, false))
            }
            _ => Err("invalid or unsupported journal checkpoint".into()),
        }
    }

    /// Serialize the inner bytes once. The checksum covers their exact encoding,
    /// including the sequence and both state machines.
    pub(super) fn stage(&self, dir: &Path) -> Result<PathBuf, String> {
        // A single staging name also bounds leftovers after repeated
        // interrupted writes to different heads.
        let temp = dir.join("snap-pending.json.tmp");
        let payload = serde_json::to_vec(self).map_err(|e| e.to_string())?;
        let crc = crc32c::crc32c(&payload);
        let mut file = staging_file(&temp)?;
        crate::fs_privacy::restrict_private_file(&temp);
        write!(
            file,
            r#"{{"journal_version":1,"crc32c":{crc},"checkpoint":"#
        )
        .and_then(|()| file.write_all(&payload))
        .and_then(|()| file.write_all(b"}"))
        .and_then(|()| file.sync_all())
        .map_err(|e| format!("could not stage journal checkpoint: {e}"))?;
        Ok(temp)
    }

    pub(super) fn publish(&self, dir: &Path, temp: &Path) -> Result<(), String> {
        fs::rename(temp, dir.join(snapshot_name(self.seq)))
            .map_err(|e| format!("could not publish journal checkpoint: {e}"))?;
        sync_directory(dir)
    }
}

/// A crash may leave a staging name behind. Unlink it under the single
/// writer guard and allocate a fresh inode without following old links.
pub(super) fn staging_file(temp: &Path) -> Result<File, String> {
    match fs::remove_file(temp) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.to_string()),
        _ => {}
    }
    File::create_new(temp).map_err(|e| e.to_string())
}

/// Called once under the cold-open guard. Only the known old and new
/// staging names can be discarded. Unrelated files are never swept.
pub(super) fn discard_staging(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if (name == "snap-pending.json.tmp"
            || name
                .strip_suffix(".tmp")
                .and_then(parse_snapshot_name)
                .is_some())
            && entry.file_type().is_ok_and(|kind| kind.is_file())
            && let Err(error) = fs::remove_file(entry.path())
        {
            tracing::warn!(%error, "could not discard abandoned checkpoint staging file");
        }
    }
}

pub(super) fn sync_directory(dir: &Path) -> Result<(), String> {
    #[cfg(unix)]
    File::open(dir)
        .and_then(|file| file.sync_all())
        .map_err(|e| format!("could not sync journal directory: {e}"))?;
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}

#[derive(Default)]
pub(super) struct Files {
    pub snapshots: Vec<(u64, PathBuf)>,
    pub segments: Vec<(u64, PathBuf)>,
}

impl Files {
    pub(super) fn read(dir: &Path) -> Result<Self, String> {
        let mut files = Self::default();
        for entry in fs::read_dir(dir).map_err(|e| e.to_string())? {
            let entry = entry.map_err(|e| e.to_string())?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if let Some(seq) = parse_snapshot_name(&name) {
                files.snapshots.push((seq, entry.path()));
            } else if let Some(first) = parse_segment_name(&name) {
                files.segments.push((first, entry.path()));
            } else if (name.starts_with("seg-") && name.ends_with(".log"))
                || (name.starts_with("snap-") && name.ends_with(".json"))
            {
                return Err(format!("invalid journal entry {name}"));
            } else {
                continue;
            }
            if !entry.file_type().map_err(|e| e.to_string())?.is_file() {
                return Err(format!("invalid journal entry {name}"));
            }
        }
        files
            .snapshots
            .sort_by_key(|(seq, _)| std::cmp::Reverse(*seq));
        files.segments.sort_by_key(|(first, _)| *first);
        if files
            .snapshots
            .windows(2)
            .any(|pair| pair[0].0 == pair[1].0)
            || files.segments.windows(2).any(|pair| pair[0].0 == pair[1].0)
            || files.segments.first().is_some_and(|(first, _)| *first == 0)
        {
            return Err("invalid journal file sequence".into());
        }
        Ok(files)
    }

    pub(super) fn needs_maintenance(&self) -> Result<bool, String> {
        if self.snapshots.len() > 1 || self.segments.len() > 1 {
            return Ok(true);
        }
        let Some((first, path)) = self.segments.first() else {
            return Ok(false);
        };
        Ok(self.snapshots.first().is_some_and(|(seq, _)| first <= seq)
            || path.metadata().map_err(|e| e.to_string())?.len() >= super::SEGMENT_MAX_BYTES)
    }
}
