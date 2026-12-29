//! One verified frame reader for open, replay and checkpointing. Only a cold
//! open can trim a torn final frame. A checkpoint must reach its exact sealed
//! head and fail closed on missing, unreadable or corrupt inputs.

use std::collections::HashSet;
use std::fs::{File, OpenOptions};
use std::io::{BufReader, Read};
use std::path::Path;

use nuo_protocol::WorkspaceEffect;

use super::checkpoint::{Checkpoint, Files};
use super::{
    CommandActPayload, CommitPayload, SaveMode, SegmentState, WorkspaceEffectFrame,
    effect_local_seq,
};
use crate::journal::frame::{self, FrameKind, HEADER_LEN};

pub(super) enum Mode {
    Open,
    Read(u64),
    Sealed(u64),
}

pub(super) struct Recovery {
    pub state: Checkpoint,
    pub base: u64,
    pub legacy: bool,
    pub deleted: bool,
    pub tail: Option<SegmentState>,
    pub bytes: u64,
}

impl Recovery {
    pub(super) fn read(files: &Files, key: &str, mode: Mode) -> Result<Self, String> {
        let (state, legacy) = match files.snapshots.first() {
            Some((seq, path)) => Checkpoint::read(path, key, *seq)
                .map_err(|e| format!("could not load {}: {e}", path.display()))?,
            None => (Checkpoint::default(), false),
        };
        let mut result = Self {
            base: state.seq,
            legacy,
            state,
            deleted: false,
            tail: None,
            bytes: 0,
        };
        let cut = match mode {
            Mode::Open => None,
            Mode::Read(seq) | Mode::Sealed(seq) => Some(seq),
        };
        let mut pending = Pending::default();
        let mut historical = legacy.then(|| super::ThreadData {
            id: key.to_owned(),
            ..Default::default()
        });
        let mut last_seen = 0;
        for (index, (first, path)) in files.segments.iter().enumerate() {
            // A new checkpoint always ends on a segment boundary. Old files
            // left by a crash after publication can safely be ignored.
            if (!legacy && *first <= result.base) || cut.is_some_and(|end| *first > end) {
                continue;
            }
            if *first <= last_seen {
                return Err(format!("overlapping journal segments at {first}"));
            }
            let mut expected = *first;
            let may_trim = matches!(mode, Mode::Open) && index + 1 == files.segments.len();
            let len = visit(path, may_trim, |header, payload| {
                if header.seq != expected || result.deleted {
                    return Err(format!(
                        "invalid journal sequence {} at {expected}",
                        header.seq
                    ));
                }
                last_seen = header.seq;
                expected = header
                    .seq
                    .checked_add(1)
                    .ok_or("journal sequence exhausted")?;
                if header.seq > result.base {
                    if header.seq != result.state.seq + 1 {
                        return Err(format!("missing journal frame before {}", header.seq));
                    }
                    result.state.seq = header.seq;
                }
                match header.kind {
                    FrameKind::Deleted => result.deleted = true,
                    FrameKind::WorkspaceEffect => {
                        let event = serde_json::from_slice(&payload).map_err(|e| e.to_string())?;
                        result.state.apply_effect(key, event)?;
                    }
                    _ if header.seq <= result.base => {
                        if let Some(prior) = historical.as_mut()
                            && matches!(
                                header.kind,
                                FrameKind::Metadata | FrameKind::Full | FrameKind::Delta
                            )
                        {
                            recover_attempts(prior, &payload)?;
                        }
                    }
                    _ => pending.push(&mut result.state, key, header, payload)?,
                }
                Ok(matches!(mode, Mode::Read(seq) if seq == header.seq))
            })
            .map_err(|e| format!("could not replay {}: {e}", path.display()))?;
            result.bytes = result.bytes.saturating_add(len);
            // A torn rotation can leave an empty path whose first sequence
            // no longer matches the checkpoint successor. Never reopen it
            // as an earlier or later sequence.
            result.tail = (len > 0 && last_seen >= result.base).then(|| SegmentState {
                path: path.clone(),
                len,
            });
        }
        pending.flush(&mut result.state, key, false)?;
        // Some legacy snapshots included only dirty attempts. Previously
        // pruned segments can leave gaps, so recover only settled keys from
        // surviving segments, and only when the snapshot and tail lack them.
        if let (Some(prior), Some(data)) = (historical, result.state.data.as_mut()) {
            let current = data.request_usage_records.records();
            let present: HashSet<_> = current.iter().map(|record| &record.key).collect();
            let mut missing: Vec<_> = prior
                .request_usage_records
                .records()
                .iter()
                .filter(|row| row.status.is_terminal() && !present.contains(&row.key))
                .cloned()
                .collect();
            if !missing.is_empty() {
                missing.extend_from_slice(current);
                data.request_usage_records = missing.into();
            }
        }
        if let Some(end) = cut
            && result.state.seq != end
        {
            return Err(format!(
                "journal replay reached {} instead of sealed head {end}",
                result.state.seq
            ));
        }
        Ok(result)
    }
}

/// Keep a bounded window of thread frames. Legacy journals often contain
/// thousands of successive Full rewrites. A newer Full supersedes pending
/// dialogue exactly, but never supersedes the independently folded effects.
#[derive(Default)]
struct Pending {
    bytes: usize,
    frames: Vec<(frame::Header, Vec<u8>)>,
}

impl Pending {
    fn push(
        &mut self,
        state: &mut Checkpoint,
        key: &str,
        header: frame::Header,
        payload: Vec<u8>,
    ) -> Result<(), String> {
        if header.kind == FrameKind::Full
            || self.bytes.saturating_add(payload.len()) > 16 * 1024 * 1024
            || self.frames.len() >= 512
        {
            self.flush(state, key, header.kind == FrameKind::Full)?;
        }
        self.bytes += payload.len();
        self.frames.push((header, payload));
        Ok(())
    }

    fn flush(&mut self, state: &mut Checkpoint, key: &str, superseded: bool) -> Result<(), String> {
        self.bytes = 0;
        for (header, payload) in self.frames.drain(..) {
            let mode = match header.kind {
                FrameKind::Metadata => SaveMode::MetadataOnly,
                FrameKind::Delta => SaveMode::Delta,
                FrameKind::Full => SaveMode::FullRewrite,
                FrameKind::Usage => {
                    let records: Vec<nuo_protocol::RequestUsageRecord> =
                        serde_json::from_slice(&payload).map_err(|e| e.to_string())?;
                    let data = state.data.as_mut().ok_or("usage frame has no thread")?;
                    if records.iter().any(|row| row.key.session_id != data.id) {
                        return Err("usage frame belongs to a different session".into());
                    }
                    data.apply_usage_upserts(&records);
                    continue;
                }
                FrameKind::CommandAct => {
                    let act: CommandActPayload =
                        serde_json::from_slice(&payload).map_err(|e| e.to_string())?;
                    if let Some(data) = &mut state.data {
                        if let Some(slot) = data.commands.get_mut(act.seq as usize) {
                            *slot = act.record;
                        } else {
                            data.commands.push(act.record);
                        }
                    }
                    continue;
                }
                FrameKind::Deleted | FrameKind::WorkspaceEffect => unreachable!(),
            };
            if superseded {
                let data = state.data.get_or_insert_with(|| super::ThreadData {
                    id: key.to_owned(),
                    ..Default::default()
                });
                recover_attempts(data, &payload)?;
                continue;
            }
            let commit: CommitPayload =
                serde_json::from_slice(&payload).map_err(|e| e.to_string())?;
            if commit.data.id != key {
                return Err("journal belongs to a different session".into());
            }
            state.last_op = Some((commit.op_id, header.seq));
            match &mut state.data {
                Some(base) => base.apply_journal_commit(commit.data, mode),
                None => state.data = Some(commit.data),
            }
            if let Some(data) = &mut state.data {
                data.apply_usage_upserts(&commit.usage_upserts);
            }
        }
        Ok(())
    }
}

/// Retain keyed attempts from an otherwise superseded rewrite without
/// materializing its transcript. The next Full can carry a dirty subset.
fn recover_attempts(data: &mut super::ThreadData, payload: &[u8]) -> Result<(), String> {
    #[derive(serde::Deserialize)]
    struct Attempts {
        id: String,
        #[serde(default)]
        request_usage_records: Vec<nuo_protocol::RequestUsageRecord>,
    }
    #[derive(serde::Deserialize)]
    struct UsageOnly {
        data: Attempts,
        #[serde(default)]
        usage_upserts: Vec<nuo_protocol::RequestUsageRecord>,
    }
    let commit: UsageOnly = serde_json::from_slice(payload).map_err(|e| e.to_string())?;
    if commit.data.id != data.id {
        return Err("journal belongs to a different session".into());
    }
    data.apply_usage_upserts(&commit.data.request_usage_records);
    data.apply_usage_upserts(&commit.usage_upserts);
    Ok(())
}

impl Checkpoint {
    fn apply_effect(&mut self, key: &str, event: WorkspaceEffectFrame) -> Result<(), String> {
        use WorkspaceEffectFrame::*;
        let completed = match &event {
            RecordedCompleted {
                completed_at_ms, ..
            } => Some(*completed_at_ms),
            _ => None,
        };
        let mut observe = |id| self.max_effect_seq = self.max_effect_seq.max(effect_local_seq(id));
        match event {
            Started { effect_id, effect }
            | RecordedCompleted {
                effect_id, effect, ..
            } => {
                if effect.thread_id != key {
                    return Err("workspace effect belongs to a different session".into());
                }
                observe(effect_id);
                self.effects.entry(effect_id).or_insert(WorkspaceEffect {
                    id: effect_id,
                    thread_id: effect.thread_id,
                    round_id: effect.round_id,
                    turn_id: effect.turn_id,
                    call_id: effect.call_id,
                    seq: effect.seq,
                    tool_name: effect.tool_name,
                    path: effect.path,
                    op: effect.op,
                    effect_class: effect.effect_class,
                    before_hash: effect.before_hash,
                    after_hash: effect.after_hash,
                    irreversible_reason: effect.irreversible_reason,
                    completed_at_ms: completed,
                    reversed_at_ms: None,
                    reversal_note: None,
                    expired_at_ms: None,
                    created_at_ms: effect.created_at_ms,
                });
            }
            Completed {
                effect_id,
                after_hash,
                completed_at_ms,
            } => {
                observe(effect_id);
                if let Some(row) = self.effects.get_mut(&effect_id)
                    && row.completed_at_ms.is_none()
                {
                    row.after_hash = after_hash;
                    row.completed_at_ms = Some(completed_at_ms);
                }
            }
            Reversed {
                effect_id,
                reversed_at_ms,
                note,
            } => {
                observe(effect_id);
                if let Some(row) = self.effects.get_mut(&effect_id)
                    && row.reversed_at_ms.is_none()
                {
                    row.reversed_at_ms = Some(reversed_at_ms);
                    row.reversal_note = note;
                }
            }
            Expired {
                effect_id,
                expired_at_ms,
            } => {
                observe(effect_id);
                if let Some(row) = self.effects.get_mut(&effect_id) {
                    row.expired_at_ms.get_or_insert(expired_at_ms);
                }
            }
            ExpiredBatch {
                effect_ids,
                expired_at_ms,
            } => {
                for id in effect_ids {
                    observe(id);
                    if let Some(row) = self.effects.get_mut(&id) {
                        row.expired_at_ms.get_or_insert(expired_at_ms);
                    }
                }
            }
        }
        Ok(())
    }
}

fn visit(
    path: &Path,
    may_trim: bool,
    mut consume: impl FnMut(frame::Header, Vec<u8>) -> Result<bool, String>,
) -> Result<u64, String> {
    let file = File::open(path).map_err(|e| e.to_string())?;
    let len = file.metadata().map_err(|e| e.to_string())?.len();
    let mut reader = BufReader::with_capacity(64 * 1024, file);
    let mut offset = 0u64;
    while offset < len {
        let mut buf = [0; HEADER_LEN];
        if len - offset < HEADER_LEN as u64 {
            break;
        }
        reader.read_exact(&mut buf).map_err(|e| e.to_string())?;
        let header = frame::decode_header(&buf)?;
        let next = offset + HEADER_LEN as u64 + header.payload_len as u64;
        if next > len {
            break;
        }
        let mut bytes = vec![0; header.payload_len];
        reader.read_exact(&mut bytes).map_err(|e| e.to_string())?;
        if let Err(error) = frame::verify_payload(header, &bytes) {
            if next != len || !may_trim {
                return Err(error);
            }
            break;
        }
        offset = next;
        if consume(header, bytes)? {
            return Ok(offset);
        }
    }
    if offset < len {
        if !may_trim {
            return Err(format!("incomplete sealed journal frame at {offset}"));
        }
        tracing::warn!(path = %path.display(), offset, len, "truncating torn journal tail");
        let file = OpenOptions::new()
            .write(true)
            .open(path)
            .map_err(|e| e.to_string())?;
        file.set_len(offset)
            .and_then(|()| file.sync_all())
            .map_err(|e| e.to_string())?;
    }
    Ok(offset)
}
