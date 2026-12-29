//! One session's append-only journal: segment files, snapshots, and recovery
//!
//! The journal is the durable **source of truth** for a session. SQLite is a
//! derived projection that is updated after the journal ack; it may lag, and
//! it can be rebuilt from these files.
//!
//! On-disk layout:
//!
//! ```text
//! <journal_root>/<session_id>/
//!   seg-00000000000000000001.log   # frames, rotated at 64 MiB
//!   snap-00000000000000000512.json # verified thread + effects checkpoint
//! ```
//!
//! Replay starts at the published checkpoint. Only cold open can recover a
//! torn final append. Compaction verifies the entire sealed prefix before
//! publishing a new checkpoint and reclaiming those files.

mod checkpoint;
mod recovery;

use checkpoint::{Checkpoint, Files, sync_directory};
use recovery::{Mode, Recovery};
use std::collections::HashMap;
use std::fs;
#[cfg(test)]
use std::fs::OpenOptions;
use std::io::{self, Write};
#[cfg(test)]
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock, Weak};

use serde::{Deserialize, Serialize};

use super::frame;
#[cfg(test)]
use super::frame::HEADER_LEN;
use super::lane::JournalRuntime;
use crate::db::SaveMode;
use crate::thread::ThreadData;

/// Rotate a segment before it reaches this size. Frames are appended, never
/// rewritten in place, so a bounded segment makes recovery and pruning
/// predictable without ever touching a live file.
const SEGMENT_MAX_BYTES: u64 = 64 * 1024 * 1024;
/// Number of commits between automatic snapshots. A snapshot bounds replay
/// time; it is a cold-path optimisation, never part of a commit.
const SNAPSHOT_EVERY: u64 = 512;
/// Terminal-deletion marker inside a session directory.
const DELETED_MARKER: &str = "DELETED";

/// A point-in-time full session state written beside the segments.
#[derive(Deserialize)]
struct CommitPayload {
    /// Logical operation identity. Replaying the same id returns the original
    /// seq instead of appending a duplicate frame.
    op_id: String,
    data: ThreadData,
    #[serde(default)]
    usage_upserts: Vec<nuo_protocol::RequestUsageRecord>,
}

/// The same payload, borrowed for encoding.
///
/// A commit already owns its `ThreadData` and hands it to the projection right
/// after the append; deriving `Serialize` on the owned struct forced a full
/// clone of the session (transcript included) purely to feed the encoder. The
/// borrowed twin has the identical wire shape — the field order and names are
/// the contract — and costs nothing.
#[derive(Serialize)]
struct CommitPayloadRef<'a> {
    op_id: &'a str,
    data: &'a ThreadData,
    usage_upserts: &'a [nuo_protocol::RequestUsageRecord],
}

/// Append-only command act frame payload.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct CommandActPayload {
    seq: u64,
    record: nuo_protocol::CommandRecord,
}

/// Durable workspace effect lifecycle frame payload.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) enum WorkspaceEffectFrame {
    Started {
        effect_id: i64,
        effect: crate::workspace_effects::NewOwnedEffect,
    },
    RecordedCompleted {
        effect_id: i64,
        effect: crate::workspace_effects::NewOwnedEffect,
        completed_at_ms: u64,
    },
    Completed {
        effect_id: i64,
        after_hash: Option<String>,
        completed_at_ms: u64,
    },
    Reversed {
        effect_id: i64,
        reversed_at_ms: u64,
        note: Option<String>,
    },
    ExpiredBatch {
        effect_ids: Vec<i64>,
        expired_at_ms: u64,
    },
    Expired {
        effect_id: i64,
        expired_at_ms: u64,
    },
}

/// Construct a deterministic, shard-safe positive `i64` effect id from the
/// thread id and a thread-local monotonic counter.
fn compose_effect_id(thread_id: &str, local_seq: u32) -> i64 {
    let prefix = (crc32c::crc32c(thread_id.as_bytes()) & 0x7fff_ffff) as i64;
    (prefix << 32) | (local_seq as i64)
}

fn effect_local_seq(effect_id: i64) -> u32 {
    (effect_id as u64 & 0xffff_ffff) as u32
}

#[derive(Debug, Clone)]
struct SegmentState {
    path: PathBuf,
    len: u64,
}

/// The lane keeps the append lease through sync, even when an awaiting
/// task is cancelled. A successor can only rescan after the lane has stopped
/// touching this session. Retaining the writer also pins the registry slot.
pub(super) struct AppendLease {
    _writer: Option<Arc<SessionJournal>>,
    _gate: tokio::sync::OwnedMutexGuard<()>,
}

/// Each session has its own layout guard. The process registry is held
/// only for slot lookup, never for disk I/O. A read pins the published
/// layout while open, publication and deletion require exclusive access.
type Slot = RwLock<Weak<SessionJournal>>;

fn slot_for(dir: &Path) -> Arc<Slot> {
    static REGISTRY: OnceLock<Mutex<HashMap<PathBuf, Weak<Slot>>>> = OnceLock::new();
    let registry = REGISTRY.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = registry.lock().unwrap_or_else(|poison| poison.into_inner());
    if let Some(slot) = guard.get(dir).and_then(Weak::upgrade) {
        return slot;
    }
    if guard.len() == guard.capacity() {
        guard.retain(|_, entry| entry.strong_count() > 0);
    }
    let slot = Arc::new(Slot::default());
    guard.insert(dir.to_owned(), Arc::downgrade(&slot));
    slot
}

/// Capture a short-lived backup manifest without opening inactive sessions.
/// No async worker can block waiting for an append that needs that worker.
pub(crate) fn with_stable_session<T>(
    dir: &Path,
    capture: impl FnOnce() -> io::Result<T>,
) -> io::Result<T> {
    let slot = slot_for(dir);
    let guard = slot.read().unwrap_or_else(|poison| poison.into_inner());
    let journal = guard.upgrade();
    let _append = journal
        .as_ref()
        .map(|j| j.append_gate.try_lock())
        .transpose()
        .map_err(|_| io::Error::from(io::ErrorKind::WouldBlock))?;
    if journal
        .as_ref()
        .is_some_and(|j| j.rescan.load(Ordering::Acquire))
    {
        return Err(io::Error::other("session requires recovery before backup"));
    }
    capture()
}

pub(crate) fn needs_maintenance(dir: &Path) -> Result<bool, String> {
    if !dir.symlink_metadata().map_err(|e| e.to_string())?.is_dir()
        || dir
            .join(DELETED_MARKER)
            .try_exists()
            .map_err(|e| e.to_string())?
    {
        return Ok(false);
    }
    Files::read(dir)?.needs_maintenance()
}

/// One session's journal. Shared per process: two `ThreadSession` values that
/// name the same session must append through the same seq counter and lane.
pub(crate) struct SessionJournal {
    dir: PathBuf,
    key: String,
    runtime: Arc<JournalRuntime>,
    seq: AtomicU64,
    slot: Arc<Slot>,
    has_thread: AtomicBool,
    compacted_upto: AtomicU64,
    pending_bytes: AtomicU64,
    compacting: Mutex<()>,
    scheduled: AtomicBool,
    next_effect_seq: AtomicU64,
    append_gate: Arc<tokio::sync::Mutex<()>>,
    segment: Mutex<SegmentState>,
    last_op: Mutex<Option<(String, u64)>>,
    rescan: AtomicBool,
    deleted: AtomicBool,
    /// Test-only fault injection: the next append fails without writing.
    /// Exists so a durability test can drive the *failure* branch of every
    /// mutating accessor, which is otherwise unreachable without breaking the
    /// filesystem underneath a live file descriptor.
    #[cfg(test)]
    fail_next_append: AtomicBool,
    init_error: Option<String>,
}

impl std::fmt::Debug for SessionJournal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionJournal")
            .field("dir", &self.dir)
            .field("seq", &self.seq.load(Ordering::Relaxed))
            .field("init_error", &self.init_error)
            .finish_non_exhaustive()
    }
}

impl SessionJournal {
    /// Open (or reuse) the journal for `session_id` under `journal_root`.
    ///
    /// The process-wide registry guarantees one writer per session directory,
    /// so seq allocation and tail recovery cannot race between two stores that
    /// name the same session.
    pub(crate) fn shared(journal_root: &Path, session_id: &str) -> Arc<Self> {
        let dir = journal_root.join(session_id);
        let slot = slot_for(&dir);
        if let Some(existing) = slot.read().unwrap_or_else(|p| p.into_inner()).upgrade() {
            return existing;
        }
        let mut writer = slot.write().unwrap_or_else(|p| p.into_inner());
        if let Some(existing) = writer.upgrade() {
            return existing;
        }
        let journal = Arc::new(Self::open_in_slot(
            dir,
            session_id.to_string(),
            Arc::clone(&slot),
        ));
        *writer = Arc::downgrade(&journal);
        journal
    }

    #[cfg(test)]
    fn open(dir: PathBuf, key: String) -> Self {
        Self::open_in_slot(dir, key, Arc::new(Slot::default()))
    }

    fn open_in_slot(dir: PathBuf, key: String, slot: Arc<Slot>) -> Self {
        let mut journal = Self {
            runtime: JournalRuntime::global(),
            slot,
            seq: AtomicU64::new(0),
            has_thread: AtomicBool::new(false),
            compacted_upto: AtomicU64::new(0),
            next_effect_seq: AtomicU64::new(1),
            pending_bytes: AtomicU64::new(0),
            compacting: Mutex::new(()),
            scheduled: AtomicBool::new(false),
            append_gate: Arc::new(tokio::sync::Mutex::new(())),
            segment: Mutex::new(SegmentState {
                path: dir.join(segment_name(1)),
                len: 0,
            }),
            last_op: Mutex::new(None),
            rescan: AtomicBool::new(false),
            deleted: AtomicBool::new(false),
            #[cfg(test)]
            fail_next_append: AtomicBool::new(false),
            init_error: None,
            dir,
            key,
        };
        journal.init_error = journal.initialize().err();
        if journal.init_error.is_none() {
            checkpoint::discard_staging(&journal.dir);
        }
        journal
    }

    fn initialize(&self) -> Result<(), String> {
        if self.dir.is_symlink() || self.dir.parent().is_some_and(Path::is_symlink) {
            return Err("refusing a symlinked journal directory".into());
        }
        crate::fs_privacy::ensure_private_dir(&self.dir).map_err(|e| e.to_string())?;
        match self.dir.join(DELETED_MARKER).symlink_metadata() {
            Ok(meta) if meta.is_file() => {
                self.deleted.store(true, Ordering::Release);
                return Ok(());
            }
            Ok(_) => return Err("invalid session deletion marker".into()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.to_string()),
        }
        let recovered = Recovery::read(&Files::read(&self.dir)?, &self.key, Mode::Open)?;
        self.deleted.store(recovered.deleted, Ordering::Release);
        self.compacted_upto.store(recovered.base, Ordering::Release);
        self.pending_bytes.store(recovered.bytes, Ordering::Release);
        self.has_thread
            .store(recovered.state.data.is_some(), Ordering::Release);
        let seq = recovered.state.seq;
        self.seq.store(seq, Ordering::Release);
        self.next_effect_seq.fetch_max(
            u64::from(recovered.state.max_effect_seq) + 1,
            Ordering::AcqRel,
        );
        *self.last_op.lock().unwrap_or_else(|p| p.into_inner()) = recovered.state.last_op;
        *self.segment.lock().unwrap_or_else(|p| p.into_inner()) =
            recovered.tail.unwrap_or_else(|| self.next_segment(seq));
        Ok(())
    }

    fn next_segment(&self, seq: u64) -> SegmentState {
        SegmentState {
            path: self.dir.join(segment_name(seq.saturating_add(1))),
            len: 0,
        }
    }

    pub(crate) fn ensure_ready(&self) -> Result<(), String> {
        if let Some(error) = &self.init_error {
            return Err(error.clone());
        }
        Ok(())
    }

    /// Test-only: make the next [`Self::append`] fail.
    #[cfg(test)]
    pub(crate) fn fail_next_append(&self) {
        self.fail_next_append.store(true, Ordering::Release);
    }

    /// Highest seq durably appended (or recovered) so far.
    pub(crate) fn durable_seq(&self) -> u64 {
        self.seq.load(Ordering::Acquire)
    }

    /// Append one commit and wait for its per-file `fdatasync`.
    ///
    /// The payload is the same `ThreadData` granularity the projection uses,
    /// so a frame is self-describing: metadata, a transcript delta, or a full
    /// rewrite.
    pub(crate) async fn append(
        &self,
        operation_id: &str,
        mode: SaveMode,
        data: &ThreadData,
        usage: &[nuo_protocol::RequestUsageRecord],
    ) -> Result<u64, String> {
        let payload = serde_json::to_vec(&CommitPayloadRef {
            op_id: operation_id,
            data,
            usage_upserts: usage,
        })
        .map_err(|error| format!("could not encode journal commit: {error}"))?;
        let kind = frame::FrameKind::from_save_mode(mode);

        self.write_frame(kind, &payload, Some(operation_id)).await
    }

    async fn append_raw(&self, kind: frame::FrameKind, payload: &[u8]) -> Result<u64, String> {
        self.write_frame(kind, payload, None).await
    }

    async fn append_lease(&self) -> Result<Arc<AppendLease>, String> {
        self.ensure_ready()?;
        let gate = Arc::clone(&self.append_gate).lock_owned().await;
        if self.rescan.load(Ordering::Acquire) {
            let _layout = self.slot.write().unwrap_or_else(|p| p.into_inner());
            self.initialize()?;
            // A concurrent checkpoint may already have sealed the recovered
            // tail. Starting a fresh segment never writes into that prefix.
            *self.segment.lock().unwrap_or_else(|p| p.into_inner()) =
                self.next_segment(self.durable_seq());
            self.rescan.store(false, Ordering::Release);
        }
        Ok(Arc::new(AppendLease {
            _writer: self
                .slot
                .read()
                .unwrap_or_else(|p| p.into_inner())
                .upgrade(),
            _gate: gate,
        }))
    }

    async fn write_frame(
        &self,
        kind: frame::FrameKind,
        payload: &[u8],
        operation_id: Option<&str>,
    ) -> Result<u64, String> {
        if payload.len() > frame::MAX_PAYLOAD_BYTES {
            return Err("journal frame exceeds the replay limit".into());
        }
        #[cfg(test)]
        if self.fail_next_append.swap(false, Ordering::AcqRel) {
            return Err("injected journal append failure".to_string());
        }
        let gate = self.append_lease().await?;
        if self.deleted.load(Ordering::Acquire) {
            return Err("journal was deleted".into());
        }
        if let Some(op) = operation_id
            && let Some((id, seq)) = self
                .last_op
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .as_ref()
            && op == id
        {
            return Ok(*seq);
        }
        let seq = self
            .durable_seq()
            .checked_add(1)
            .ok_or("journal sequence exhausted")?;
        let bytes = frame::encode(seq, kind, payload);
        let len = bytes.len() as u64;
        let path = {
            let mut segment = self.segment.lock().unwrap_or_else(|p| p.into_inner());
            if segment.len > 0 && segment.len.saturating_add(len) > SEGMENT_MAX_BYTES {
                *segment = self.next_segment(seq - 1);
            }
            segment.len = segment.len.saturating_add(len);
            segment.path.clone()
        };
        self.rescan.store(true, Ordering::Release);
        self.runtime
            .submit_with_lease(&self.key, path, bytes, Some(Arc::clone(&gate)))
            .await
            .map_err(|e| format!("could not submit journal append: {e}"))?
            .await
            .map_err(|_| "journal lane dropped the append")?
            .map_err(|e| format!("journal append failed: {e}"))?;
        if matches!(
            kind,
            frame::FrameKind::Full | frame::FrameKind::Metadata | frame::FrameKind::Delta
        ) {
            self.has_thread.store(true, Ordering::Release);
        }
        self.pending_bytes.fetch_add(len, Ordering::AcqRel);
        self.seq.store(seq, Ordering::Release);
        if let Some(op) = operation_id {
            *self.last_op.lock().unwrap_or_else(|p| p.into_inner()) = Some((op.to_owned(), seq));
        }
        self.rescan.store(false, Ordering::Release);
        drop(gate);
        self.schedule_checkpoint();
        Ok(seq)
    }

    /// Standalone checkpoints carry only the attempts that changed. Turn
    /// commits continue to carry usage atomically beside their transcript delta.
    pub(crate) async fn append_usage(
        &self,
        records: &[nuo_protocol::RequestUsageRecord],
    ) -> Result<u64, String> {
        let payload = serde_json::to_vec(records)
            .map_err(|error| format!("could not encode usage frame: {error}"))?;
        self.append_raw(frame::FrameKind::Usage, &payload).await
    }

    /// Append one command act durably (`O(1)`).
    pub(crate) async fn append_command_act(
        &self,
        act_seq: u64,
        record: &nuo_protocol::CommandRecord,
    ) -> Result<u64, String> {
        let payload = serde_json::to_vec(&CommandActPayload {
            seq: act_seq,
            record: record.clone(),
        })
        .map_err(|error| format!("could not encode command act frame: {error}"))?;
        self.append_raw(frame::FrameKind::CommandAct, &payload)
            .await
    }

    fn alloc_effect_id(&self) -> Result<i64, String> {
        let local = self.next_effect_seq.fetch_add(1, Ordering::AcqRel);
        let local = u32::try_from(local).map_err(|_| "workspace effect sequence exhausted")?;
        Ok(compose_effect_id(&self.key, local))
    }

    /// Append a write-ahead workspace effect (`fdatasync` durable).
    pub(crate) async fn append_workspace_effect_started(
        &self,
        effect: &crate::workspace_effects::NewOwnedEffect,
    ) -> Result<(u64, i64), String> {
        let effect_id = self.alloc_effect_id()?;
        let payload = serde_json::to_vec(&WorkspaceEffectFrame::Started {
            effect_id,
            effect: effect.clone(),
        })
        .map_err(|error| format!("could not encode workspace effect frame: {error}"))?;
        let seq = self
            .append_raw(frame::FrameKind::WorkspaceEffect, &payload)
            .await?;
        Ok((seq, effect_id))
    }

    /// Append a non-reversible completed workspace effect receipt (`fdatasync` durable).
    pub(crate) async fn append_workspace_effect_completed_receipt(
        &self,
        effect: &crate::workspace_effects::NewOwnedEffect,
        completed_at_ms: u64,
    ) -> Result<(u64, i64), String> {
        let effect_id = self.alloc_effect_id()?;
        let payload = serde_json::to_vec(&WorkspaceEffectFrame::RecordedCompleted {
            effect_id,
            effect: effect.clone(),
            completed_at_ms,
        })
        .map_err(|error| format!("could not encode workspace effect receipt frame: {error}"))?;
        let seq = self
            .append_raw(frame::FrameKind::WorkspaceEffect, &payload)
            .await?;
        Ok((seq, effect_id))
    }

    /// Append a completion stamp for a write-ahead workspace effect.
    pub(crate) async fn append_workspace_effect_completed(
        &self,
        effect_id: i64,
        after_hash: Option<&str>,
        completed_at_ms: u64,
    ) -> Result<u64, String> {
        let payload = serde_json::to_vec(&WorkspaceEffectFrame::Completed {
            effect_id,
            after_hash: after_hash.map(ToString::to_string),
            completed_at_ms,
        })
        .map_err(|error| format!("could not encode workspace effect completion: {error}"))?;
        self.append_raw(frame::FrameKind::WorkspaceEffect, &payload)
            .await
    }

    /// Append a reversal stamp for a workspace effect.
    pub(crate) async fn append_workspace_effect_reversed(
        &self,
        effect_id: i64,
        reversed_at_ms: u64,
        note: Option<&str>,
    ) -> Result<u64, String> {
        let payload = serde_json::to_vec(&WorkspaceEffectFrame::Reversed {
            effect_id,
            reversed_at_ms,
            note: note.map(ToString::to_string),
        })
        .map_err(|error| format!("could not encode workspace effect reversal: {error}"))?;
        self.append_raw(frame::FrameKind::WorkspaceEffect, &payload)
            .await
    }

    pub(crate) async fn append_workspace_effects_expired(
        &self,
        effect_ids: &[i64],
        expired_at_ms: u64,
    ) -> Result<u64, String> {
        let payload = serde_json::to_vec(&WorkspaceEffectFrame::ExpiredBatch {
            effect_ids: effect_ids.to_vec(),
            expired_at_ms,
        })
        .map_err(|e| format!("could not encode workspace effect expiry: {e}"))?;
        self.append_raw(frame::FrameKind::WorkspaceEffect, &payload)
            .await
    }

    pub(crate) fn load_with_effects(
        &self,
    ) -> Result<(Option<ThreadData>, Vec<nuo_protocol::WorkspaceEffect>), String> {
        self.ensure_ready()?;
        let _layout = self.slot.read().unwrap_or_else(|p| p.into_inner());
        if self.is_deleted() {
            return Ok((None, Vec::new()));
        }
        let head = self.durable_seq();
        let recovered = Recovery::read(&Files::read(&self.dir)?, &self.key, Mode::Read(head))?;
        let mut effects: Vec<_> = recovered.state.effects.into_values().collect();
        effects.sort_by_key(|e| (e.seq, e.id));
        Ok((recovered.state.data, effects))
    }

    pub(crate) fn load(&self) -> Result<Option<ThreadData>, String> {
        Ok(self.load_with_effects()?.0)
    }

    /// Effect or command events can precede the first dialogue commit.
    /// A standalone usage update requires a durable thread identity.
    pub(crate) fn has_thread(&self) -> bool {
        self.has_thread.load(Ordering::Acquire)
    }

    fn has_state(&self) -> bool {
        self.durable_seq() > 0 || self.dir.join(snapshot_name(0)).exists()
    }

    /// Whether this journal is terminally deleted.
    pub(crate) fn is_deleted(&self) -> bool {
        self.deleted.load(Ordering::Acquire) || self.dir.join(DELETED_MARKER).exists()
    }

    /// Append a terminal `Deleted` frame, then replace the journal body with a
    /// small marker. The frame makes the deletion durable before the segments
    /// are reclaimed; the marker keeps it terminal across restarts.
    pub(crate) async fn mark_deleted(&self) -> Result<(), String> {
        let gate = self.append_lease().await?;
        if self
            .dir
            .join(DELETED_MARKER)
            .symlink_metadata()
            .is_ok_and(|m| m.is_file())
        {
            self.deleted.store(true, Ordering::Release);
            let _layout = self.slot.write().unwrap_or_else(|p| p.into_inner());
            self.reclaim_body();
            return Ok(());
        }
        if !self.deleted.load(Ordering::Acquire) {
            let seq = self.seq.load(Ordering::Acquire).saturating_add(1);
            let bytes = frame::encode(seq, frame::FrameKind::Deleted, &[]);
            let path = self
                .segment
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .path
                .clone();
            self.rescan.store(true, Ordering::Release);
            let ack = self
                .runtime
                .submit_with_lease(&self.key, path, bytes, Some(Arc::clone(&gate)))
                .await
                .map_err(|error| format!("could not submit journal deletion: {error}"))?;
            match ack.await {
                Ok(Ok(())) => {}
                Ok(Err(error)) => return Err(format!("journal deletion failed: {error}")),
                Err(_) => return Err("journal lane dropped the deletion".to_string()),
            }
            self.seq.store(seq, Ordering::Release);
            self.rescan.store(false, Ordering::Release);
            self.deleted.store(true, Ordering::Release);
        }
        let _layout = self.slot.write().unwrap_or_else(|p| p.into_inner());
        let marker = self.dir.join(DELETED_MARKER);
        let temp = marker.with_extension("tmp");
        let mut file = checkpoint::staging_file(&temp)?;
        file.write_all(b"deleted")
            .and_then(|()| file.sync_all())
            .map_err(|e| e.to_string())?;
        drop(file);
        fs::rename(&temp, &marker).map_err(|error| error.to_string())?;
        sync_directory(&self.dir)?;
        self.reclaim_body();
        self.deleted.store(true, Ordering::Release);
        Ok(())
    }

    /// Remove the transcript body under a terminal `DELETED` marker. The
    /// marker is the receipt; the segments have no reader once it exists.
    fn reclaim_body(&self) {
        if let Ok(entries) = fs::read_dir(&self.dir) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if name.starts_with("seg-") || name.starts_with("snap-") {
                    let _ = fs::remove_file(entry.path());
                }
            }
        }
    }

    /// Materialize an unjournaled SQLite session at sequence zero.
    pub(crate) fn import(&self, data: &ThreadData) -> Result<(), String> {
        self.ensure_ready()?;
        let _gate = self.append_gate.try_lock().map_err(|_| "journal is busy")?;
        let _layout = self.slot.write().unwrap_or_else(|p| p.into_inner());
        if self.has_state() || self.is_deleted() {
            return Ok(());
        }
        let state = Checkpoint {
            data: Some(data.clone()),
            ..Default::default()
        };
        let temp = state.stage(&self.dir)?;
        state.publish(&self.dir, &temp)?;
        self.has_thread.store(true, Ordering::Release);
        Ok(())
    }

    fn threshold_reached(&self) -> bool {
        self.durable_seq()
            .saturating_sub(self.compacted_upto.load(Ordering::Acquire))
            >= SNAPSHOT_EVERY
            || self.pending_bytes.load(Ordering::Acquire) >= SEGMENT_MAX_BYTES
    }

    /// One coalesced job per session. This is shared by every frame type,
    /// including sessions that only receive workspace effects or usage.
    fn schedule_checkpoint(&self) {
        if !self.threshold_reached() {
            return;
        }
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let Some(journal) = self.slot.try_read().ok().and_then(|s| s.upgrade()) else {
            return;
        };
        if self.scheduled.swap(true, Ordering::AcqRel) {
            return;
        }
        handle.spawn_blocking(move || {
            let result = journal.compact_if_needed();
            journal.scheduled.store(false, Ordering::Release);
            match result {
                Ok(true) => journal.schedule_checkpoint(),
                Ok(false) => (),
                Err(error) => {
                    tracing::warn!(session = %journal.key, %error, "could not checkpoint journal")
                }
            }
        });
    }

    pub(crate) fn compact_if_needed(&self) -> Result<bool, String> {
        self.checkpoint(false)
    }

    pub(crate) fn compact_pending(&self) -> Result<bool, String> {
        self.checkpoint(true)
    }

    /// Seal a cut in the append stream. Replay and staging need no append
    /// lock. Readers and backups can still pin the old layout until publish.
    fn checkpoint(&self, force: bool) -> Result<bool, String> {
        self.ensure_ready()?;
        let Ok(_single) = self.compacting.try_lock() else {
            return Ok(false);
        };
        let layout = self.slot.read().unwrap_or_else(|p| p.into_inner());
        let (files, head, covered) = {
            let Ok(_gate) = self.append_gate.try_lock() else {
                return Ok(false);
            };
            if self.is_deleted() || self.rescan.load(Ordering::Acquire) {
                return Ok(false);
            }
            let head = self.durable_seq();
            let mut files = Files::read(&self.dir)?;
            // A torn rotation can leave an empty head+1 path behind. That
            // path belongs to new appends, never to the sealed prefix.
            files.segments.retain(|(first, _)| *first <= head);
            if head == 0
                || !(self.threshold_reached()
                    || files.needs_maintenance()?
                    || force && head > self.compacted_upto.load(Ordering::Acquire))
            {
                return Ok(false);
            }
            *self.segment.lock().unwrap_or_else(|p| p.into_inner()) = self.next_segment(head);
            (files, head, self.pending_bytes.load(Ordering::Acquire))
        };
        let recovered = Recovery::read(&files, &self.key, Mode::Sealed(head))?;
        if recovered.deleted {
            return Ok(false);
        }
        let staged = if recovered.legacy || recovered.base < head {
            let temp = recovered.state.stage(&self.dir)?;
            Checkpoint::read(&temp, &self.key, head)?;
            Some(temp)
        } else {
            None
        };
        drop(layout);
        let _publish = self.slot.write().unwrap_or_else(|p| p.into_inner());
        if self.is_deleted() {
            return Ok(false);
        }
        if let Some(temp) = staged {
            recovered.state.publish(&self.dir, &temp)?;
        } else {
            // A prior crash left already-covered segments. Ensure the
            // checkpoint directory entry is durable before finishing cleanup.
            sync_directory(&self.dir)?;
        }
        self.compacted_upto.store(head, Ordering::Release);
        self.pending_bytes.fetch_sub(covered, Ordering::AcqRel);
        for (_, path) in files
            .snapshots
            .into_iter()
            .filter(|(seq, _)| *seq < head)
            .chain(files.segments)
        {
            fs::remove_file(&path)
                .map_err(|e| format!("could not reclaim {}: {e}", path.display()))?;
        }
        sync_directory(&self.dir)?;
        Ok(true)
    }
}

fn parse_snapshot_name(name: &str) -> Option<u64> {
    let digits = name.strip_prefix("snap-")?.strip_suffix(".json")?;
    digits.parse().ok()
}

fn parse_segment_name(name: &str) -> Option<u64> {
    let digits = name.strip_prefix("seg-")?.strip_suffix(".log")?;
    digits.parse().ok()
}

fn snapshot_name(seq: u64) -> String {
    format!("snap-{seq:020}.json")
}

fn segment_name(first_seq: u64) -> String {
    format!("seg-{first_seq:020}.log")
}

#[cfg(test)]
mod tests;
