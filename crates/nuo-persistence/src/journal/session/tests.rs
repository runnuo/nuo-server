use super::*;
use crate::workspace_effects::{JournalOp, NewOwnedEffect};

use crate::db::SaveMode;
use crate::thread::ThreadData;
use nuo_protocol::{Message, Role};

fn journal() -> (Arc<SessionJournal>, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let journal = SessionJournal::shared(dir.path(), "session-1");
    (journal, dir)
}

fn turn(content: &str) -> ThreadData {
    let mut data = ThreadData {
        id: "session-1".to_string(),
        updated_at: ThreadData::default().updated_at.saturating_add(1),
        ..ThreadData::default()
    };
    data.transcript
        .push(nuo_protocol::TranscriptEntry::from_message(
            0,
            &Message::new(Role::User, content.to_string()),
        ));
    data
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_commit_survives_a_fresh_open() {
    let (journal, dir) = journal();
    let first = turn("hello");
    let seq = journal
        .append("op-1", SaveMode::Delta, &first, &[])
        .await
        .unwrap();
    assert_eq!(seq, 1);

    let reopened = SessionJournal::open(dir.path().join("session-1"), "session-1".to_string());
    let loaded = reopened.load().unwrap().expect("state");
    assert_eq!(loaded.transcript.entries.len(), 1);
    assert_eq!(
        loaded.transcript.entries[0]
            .to_message()
            .map(|message| message.content),
        Some("hello".to_string())
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn re_running_deletion_reclaims_bodies_left_after_a_crash() {
    let (journal, dir) = journal();
    journal
        .append("op-1", SaveMode::Delta, &turn("hello"), &[])
        .await
        .unwrap();
    let session_dir = dir.path().join("session-1");
    // The crash window: the terminal marker is durable but the body was
    // never reclaimed. A later delete/sweep must finish the job.
    fs::write(session_dir.join(DELETED_MARKER), b"deleted").unwrap();
    assert!(
        fs::read_dir(&session_dir)
            .unwrap()
            .flatten()
            .any(|entry| { entry.file_name().to_string_lossy().starts_with("seg-") })
    );

    journal.mark_deleted().await.unwrap();

    assert!(session_dir.join(DELETED_MARKER).exists());
    assert!(!fs::read_dir(&session_dir).unwrap().flatten().any(|entry| {
        let name = entry.file_name().to_string_lossy().into_owned();
        name.starts_with("seg-") || name.starts_with("snap-")
    }));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn consecutive_commits_replay_in_order() {
    let (journal, dir) = journal();
    journal
        .append("op-1", SaveMode::Delta, &turn("one"), &[])
        .await
        .unwrap();
    journal
        .append("op-2", SaveMode::Delta, &turn("two"), &[])
        .await
        .unwrap();
    let loaded = SessionJournal::shared(dir.path(), "session-1")
        .load()
        .unwrap()
        .expect("state");
    let bodies: Vec<String> = loaded
        .transcript
        .entries
        .iter()
        .filter_map(|entry| entry.to_message())
        .map(|message| message.content)
        .collect();
    assert_eq!(bodies, vec!["one".to_string(), "two".to_string()]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn replaying_the_same_operation_is_idempotent() {
    let (journal, _dir) = journal();
    let data = turn("once");
    let first = journal
        .append("same-op", SaveMode::Delta, &data, &[])
        .await
        .unwrap();
    let again = journal
        .append("same-op", SaveMode::Delta, &data, &[])
        .await
        .unwrap();
    assert_eq!(first, again);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_snapshot_at_an_exact_seq_does_not_duplicate_later_frames() {
    let (journal, dir) = journal();
    let first = turn("m0");
    journal
        .append("op-0", SaveMode::Delta, &first, &[])
        .await
        .unwrap();
    // Snapshot the state as it stood at seq 1, then append two more
    // frames. Replay must yield the snapshot plus the two new entries,
    // never the snapshot's entry twice.
    assert!(journal.compact_pending().unwrap());
    journal
        .append("op-1", SaveMode::Delta, &turn("m1"), &[])
        .await
        .unwrap();
    journal
        .append("op-2", SaveMode::Delta, &turn("m2"), &[])
        .await
        .unwrap();
    let loaded = SessionJournal::open(dir.path().join("session-1"), "session-1".to_string())
        .load()
        .unwrap()
        .expect("state");
    let bodies: Vec<String> = loaded
        .transcript
        .entries
        .iter()
        .filter_map(|entry| entry.to_message())
        .map(|message| message.content)
        .collect();
    assert_eq!(
        bodies,
        vec!["m0".to_string(), "m1".to_string(), "m2".to_string()]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_torn_tail_is_ignored_and_the_next_append_recovers() {
    let (journal, dir) = journal();
    journal
        .append("op-1", SaveMode::Delta, &turn("kept"), &[])
        .await
        .unwrap();
    let segment = journal
        .segment
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .path
        .clone();
    let mut file = OpenOptions::new().append(true).open(&segment).unwrap();
    file.write_all(b"NJ01\x01\x00").unwrap();
    drop(file);

    let reopened = SessionJournal::open(dir.path().join("session-1"), "session-1".to_string());
    let loaded = reopened.load().unwrap().expect("state");
    assert_eq!(loaded.transcript.entries.len(), 1);

    reopened
        .append("op-2", SaveMode::Delta, &turn("after"), &[])
        .await
        .unwrap();
    let loaded = reopened.load().unwrap().expect("state");
    assert_eq!(loaded.transcript.entries.len(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_checksum_corrupt_tail_is_truncated_so_the_next_append_is_reachable() {
    let (journal, dir) = journal();
    journal
        .append("op-1", SaveMode::Delta, &turn("kept"), &[])
        .await
        .unwrap();
    let segment = journal
        .segment
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .path
        .clone();
    let valid_len = fs::metadata(&segment).unwrap().len();
    journal
        .append("op-2", SaveMode::Delta, &turn("corrupt"), &[])
        .await
        .unwrap();

    // Flip one payload byte in the second frame: its header stays
    // structurally complete, so only the checksum can see it.
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&segment)
        .unwrap();
    file.seek(SeekFrom::Start(valid_len + HEADER_LEN as u64))
        .unwrap();
    let mut byte = [0u8; 1];
    file.read_exact(&mut byte).unwrap();
    byte[0] ^= 0xff;
    file.seek(SeekFrom::Start(valid_len + HEADER_LEN as u64))
        .unwrap();
    file.write_all(&byte).unwrap();
    drop(file);

    let reopened = SessionJournal::open(dir.path().join("session-1"), "session-1".to_string());
    let loaded = reopened.load().unwrap().expect("state");
    assert_eq!(loaded.transcript.entries.len(), 1);
    assert_eq!(
        fs::metadata(&segment).unwrap().len(),
        valid_len,
        "the corrupt frame and everything after it are truncated"
    );

    reopened
        .append("op-3", SaveMode::Delta, &turn("after"), &[])
        .await
        .unwrap();
    let loaded = reopened.load().unwrap().expect("state");
    assert_eq!(loaded.transcript.entries.len(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_snapshot_bounds_replay_without_losing_the_tail() {
    let (journal, dir) = journal();
    for index in 0..3 {
        let mut delta = ThreadData {
            id: "session-1".to_string(),
            updated_at: ThreadData::default().updated_at.saturating_add(index),
            ..ThreadData::default()
        };
        delta
            .transcript
            .push(nuo_protocol::TranscriptEntry::from_message(
                0,
                &Message::new(Role::User, format!("m{index}")),
            ));
        journal
            .append(&format!("op-{index}"), SaveMode::Delta, &delta, &[])
            .await
            .unwrap();
    }
    assert!(journal.compact_pending().unwrap());
    journal
        .append("op-3", SaveMode::Delta, &turn("after-snapshot"), &[])
        .await
        .unwrap();
    let loaded = SessionJournal::shared(dir.path(), "session-1")
        .load()
        .unwrap()
        .expect("state");
    assert_eq!(loaded.transcript.entries.len(), 4);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn checkpoint_prunes_superseded_snapshots_to_bound_disk_footprint() {
    let (journal, _dir) = journal();
    for index in 1..=3u64 {
        let delta = turn(&format!("turn-{index}"));
        journal
            .append(&format!("op-{index}"), SaveMode::Delta, &delta, &[])
            .await
            .unwrap();
        assert!(journal.compact_pending().unwrap());
    }

    let snapshots = Files::read(&journal.dir).unwrap().snapshots;
    assert_eq!(
        snapshots.len(),
        1,
        "only the newest snapshot must remain after compaction: {snapshots:?}"
    );
    assert_eq!(snapshots[0].0, 3);
    let loaded = journal.load().unwrap().expect("state");
    assert_eq!(loaded.transcript.entries.len(), 3);
}

fn effect(seq: i64) -> NewOwnedEffect {
    NewOwnedEffect {
        thread_id: "session-1".into(),
        round_id: "round".into(),
        turn_id: "turn".into(),
        call_id: format!("call-{seq}"),
        seq,
        tool_name: "edit".into(),
        path: Some("file.rs".into()),
        op: JournalOp::Edit,
        effect_class: "file_bytes".into(),
        before_hash: Some("pre-image".into()),
        after_hash: None,
        irreversible_reason: None,
        created_at_ms: 100,
    }
}

#[tokio::test]
async fn checkpoint_reclaims_mixed_frames_and_preserves_the_independent_effect_ledger() {
    let (journal, dir) = journal();
    let data = turn("live");
    journal
        .append("op-1", SaveMode::FullRewrite, &data, &[])
        .await
        .unwrap();
    let (_, started) = journal
        .append_workspace_effect_started(&effect(1))
        .await
        .unwrap();
    let (_, receipt) = journal
        .append_workspace_effect_completed_receipt(&effect(2), 120)
        .await
        .unwrap();
    journal
        .append_command_act(0, &nuo_protocol::CommandRecord::new("mode", "dev"))
        .await
        .unwrap();
    assert!(journal.compact_pending().unwrap());
    assert!(Files::read(&journal.dir).unwrap().segments.is_empty());
    assert!(!journal.compact_pending().unwrap());
    drop(journal);

    let journal = SessionJournal::shared(dir.path(), "session-1");
    assert_eq!(journal.durable_seq(), 4);
    assert_eq!(
        journal
            .append("op-1", SaveMode::FullRewrite, &data, &[])
            .await
            .unwrap(),
        1
    );
    let (data, effects) = journal.load_with_effects().unwrap();
    assert_eq!(data.unwrap().commands.len(), 1);
    assert_eq!(effects.len(), 2);
    assert!(!effects[0].is_completed());
    assert_eq!(effects[1].completed_at_ms, Some(120));
    journal
        .append_workspace_effect_completed(started, Some("post-image"), 200)
        .await
        .unwrap();
    journal
        .append_workspace_effect_reversed(started, 201, Some("restored"))
        .await
        .unwrap();
    journal
        .append_workspace_effects_expired(&[started, receipt], 202)
        .await
        .unwrap();
    journal
        .append_workspace_effects_expired(&[receipt], 300)
        .await
        .unwrap();
    assert!(journal.compact_pending().unwrap());
    drop(journal);

    let journal = SessionJournal::shared(dir.path(), "session-1");
    let (_, effects) = journal.load_with_effects().unwrap();
    assert_eq!(effects[0].before_hash.as_deref(), Some("pre-image"));
    assert_eq!(effects[0].after_hash.as_deref(), Some("post-image"));
    assert_eq!(effects[0].completed_at_ms, Some(200));
    assert_eq!(effects[0].reversed_at_ms, Some(201));
    assert_eq!(effects[0].reversal_note.as_deref(), Some("restored"));
    assert!(
        effects
            .iter()
            .all(|e| e.expired_at_ms == Some(202) && !e.is_undoable())
    );
    let (seq, next) = journal
        .append_workspace_effect_started(&effect(3))
        .await
        .unwrap();
    assert_eq!(seq, 9);
    assert_eq!(next, receipt + 1);
}

#[tokio::test]
async fn legacy_snapshot_upgrades_effects_before_and_after_its_cut() {
    let (journal, dir) = journal();
    let data = turn("kept");
    let (_, id) = journal
        .append_workspace_effect_started(&effect(1))
        .await
        .unwrap();
    journal
        .append("op", SaveMode::FullRewrite, &data, &[])
        .await
        .unwrap();
    // The legacy snapshot covered dialogue but omitted all workspace facts.
    fs::write(
        journal.dir.join(snapshot_name(2)),
        serde_json::to_vec(&data).unwrap(),
    )
    .unwrap();
    journal
        .append_workspace_effect_completed(id, Some("post"), 101)
        .await
        .unwrap();
    journal
        .append("tail", SaveMode::Delta, &turn("tail"), &[])
        .await
        .unwrap();
    assert!(needs_maintenance(&journal.dir).unwrap());
    drop(journal);

    let journal = SessionJournal::shared(dir.path(), "session-1");
    assert!(journal.compact_if_needed().unwrap());
    assert!(!needs_maintenance(&journal.dir).unwrap());
    let files = Files::read(&journal.dir).unwrap();
    assert!(files.segments.is_empty());
    assert_eq!(files.snapshots.len(), 1);
    drop(journal);

    let journal = SessionJournal::shared(dir.path(), "session-1");
    let (data, effects) = journal.load_with_effects().unwrap();
    assert_eq!(data.unwrap().transcript.entries.len(), 2);
    assert_eq!(effects.len(), 1);
    assert_eq!(effects[0].id, id);
    assert_eq!(effects[0].completed_at_ms, Some(101));
}

#[tokio::test]
async fn crash_leftovers_are_reclaimed_without_replaying_covered_effects_or_the_next_tail() {
    let (journal, dir) = journal();
    journal
        .append_workspace_effect_started(&effect(1))
        .await
        .unwrap();
    let path = journal.dir.join(segment_name(1));
    let bytes = fs::read(&path).unwrap();
    // Empty head+1 path left by a rotation with no committed frame.
    let successor = journal.dir.join(segment_name(2));
    fs::write(&successor, []).unwrap();
    assert!(journal.compact_pending().unwrap());
    assert!(successor.exists());
    // Simulate a crash between the checkpoint rename and reclamation.
    fs::write(&path, bytes).unwrap();
    drop(journal);

    let journal = SessionJournal::shared(dir.path(), "session-1");
    assert!(journal.compact_if_needed().unwrap());
    assert!(!path.exists());
    journal
        .append_workspace_effect_started(&effect(2))
        .await
        .unwrap();
    assert_eq!(journal.load_with_effects().unwrap().1.len(), 2);
}

#[tokio::test]
async fn unreadable_checkpoint_or_sealed_input_never_prunes_recovery_data() {
    let (journal, dir) = journal();
    journal
        .append("a", SaveMode::Delta, &turn("durable"), &[])
        .await
        .unwrap();
    journal.compact_pending().unwrap();
    let snap = journal.dir.join(snapshot_name(1));
    journal
        .append("b", SaveMode::Delta, &turn("after"), &[])
        .await
        .unwrap();
    let segment = journal.dir.join(segment_name(2));
    let original = fs::read(&segment).unwrap();
    fs::write(&segment, &original[..original.len() - 1]).unwrap();
    assert!(journal.compact_pending().is_err());
    assert!(snap.exists() && segment.exists());
    fs::write(&segment, original).unwrap();
    let mut bytes = fs::read(&snap).unwrap();
    let marker = bytes.windows(7).position(|w| w == b"durable").unwrap();
    bytes[marker] = b'D';
    fs::write(&snap, bytes).unwrap();
    drop(journal);
    let reopened = SessionJournal::shared(dir.path(), "session-1");
    assert!(reopened.load().unwrap_err().contains("checksum mismatch"));
    assert!(reopened.compact_pending().is_err());
    assert!(snap.exists() && segment.exists());
}

#[tokio::test]
async fn a_missing_segment_prevents_publishing_a_partial_checkpoint() {
    let (journal, _dir) = journal();
    journal
        .append("a", SaveMode::Delta, &turn("first"), &[])
        .await
        .unwrap();
    *journal.segment.lock().unwrap() = journal.next_segment(1);
    journal
        .append("b", SaveMode::Delta, &turn("second"), &[])
        .await
        .unwrap();
    fs::remove_file(journal.dir.join(segment_name(1))).unwrap();
    assert!(
        journal
            .compact_pending()
            .unwrap_err()
            .contains("missing journal frame")
    );
    assert!(journal.dir.join(segment_name(2)).exists());
    assert!(!journal.dir.join(snapshot_name(2)).exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn appends_can_race_with_checkpointing_without_overlapping_cuts() {
    let (journal, dir) = journal();
    let writer = Arc::clone(&journal);
    let job = tokio::spawn(async move {
        for i in 0..80 {
            writer
                .append(
                    &format!("op-{i}"),
                    SaveMode::Delta,
                    &turn(&i.to_string()),
                    &[],
                )
                .await
                .unwrap();
            writer
                .append_workspace_effect_started(&effect(i))
                .await
                .unwrap();
        }
    });
    for _ in 0..64 {
        let runner = Arc::clone(&journal);
        tokio::task::spawn_blocking(move || runner.compact_pending())
            .await
            .unwrap()
            .unwrap();
        tokio::task::yield_now().await;
    }
    job.await.unwrap();
    journal.compact_pending().unwrap();
    drop(journal);
    let journal = SessionJournal::shared(dir.path(), "session-1");
    let (data, effects) = journal.load_with_effects().unwrap();
    assert_eq!(journal.durable_seq(), 160);
    assert_eq!(effects.len(), 80);
    assert_eq!(data.unwrap().transcript.entries.len(), 80);
}

#[cfg(unix)]
#[tokio::test]
async fn checkpoints_and_deletion_do_not_follow_symlinks_or_reuse_staging_inodes() {
    use std::os::unix::fs::symlink;
    let (journal, dir) = journal();
    journal
        .append("a", SaveMode::Delta, &turn("safe"), &[])
        .await
        .unwrap();
    let sentinel = dir.path().join("sentinel");
    fs::write(&sentinel, b"keep").unwrap();
    symlink(&sentinel, journal.dir.join("snap-pending.json.tmp")).unwrap();
    journal.compact_pending().unwrap();
    symlink(&sentinel, journal.dir.join("DELETED.tmp")).unwrap();
    journal.mark_deleted().await.unwrap();
    assert_eq!(fs::read(sentinel).unwrap(), b"keep");
    let outside = tempfile::tempdir().unwrap();
    fs::write(outside.path().join("DELETED"), b"deleted").unwrap();
    let outside_file = outside.path().join(segment_name(1));
    fs::write(&outside_file, b"keep").unwrap();
    symlink(outside.path(), dir.path().join("linked")).unwrap();
    crate::journal::sweep_deleted(dir.path());
    let linked = SessionJournal::shared(dir.path(), "linked");
    assert!(linked.ensure_ready().is_err());
    assert_eq!(fs::read(outside_file).unwrap(), b"keep");
}

#[tokio::test]
async fn auto_checkpoint_applies_to_effect_only_traffic_and_byte_pressure() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("session-1");
    fs::create_dir(&root).unwrap();
    let mut bytes = Vec::new();
    for seq in 1..SNAPSHOT_EVERY {
        let event = WorkspaceEffectFrame::Started {
            effect_id: compose_effect_id("session-1", seq as u32),
            effect: effect(seq as i64),
        };
        bytes.extend(frame::encode(
            seq,
            frame::FrameKind::WorkspaceEffect,
            &serde_json::to_vec(&event).unwrap(),
        ));
    }
    fs::write(root.join(segment_name(1)), bytes).unwrap();
    let journal = SessionJournal::shared(dir.path(), "session-1");
    journal
        .append_workspace_effect_started(&effect(SNAPSHOT_EVERY as i64))
        .await
        .unwrap();
    wait_for_checkpoint(&journal, SNAPSHOT_EVERY).await;
    assert_eq!(
        journal.load_with_effects().unwrap().1.len(),
        SNAPSHOT_EVERY as usize
    );
    // Exercise the byte threshold independently of frame count without
    // allocating a production-sized segment in this unit test.
    journal
        .pending_bytes
        .store(SEGMENT_MAX_BYTES - 1, Ordering::Release);
    journal
        .append("new", SaveMode::Delta, &turn("new"), &[])
        .await
        .unwrap();
    wait_for_checkpoint(&journal, SNAPSHOT_EVERY + 1).await;
    assert_eq!(journal.pending_bytes.load(Ordering::Acquire), 0);
    assert!(Files::read(&root).unwrap().segments.is_empty());
}

async fn wait_for_checkpoint(journal: &SessionJournal, seq: u64) {
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while journal.compacted_upto.load(Ordering::Acquire) < seq
            || journal.scheduled.load(Ordering::Acquire)
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn abandoned_ack_cannot_race_a_successor_or_reuse_its_sequence() {
    let (journal, _dir) = journal();
    let gate = journal.append_lease().await.unwrap();
    let data = turn("first");
    let payload = serde_json::to_vec(&CommitPayloadRef {
        op_id: "first",
        data: &data,
        usage_upserts: &[],
    })
    .unwrap();
    let bytes = frame::encode(1, frame::FrameKind::Delta, &payload);
    journal.rescan.store(true, Ordering::Release);
    let ack = journal
        .runtime
        .submit_with_lease(
            &journal.key,
            journal.dir.join(segment_name(1)),
            bytes,
            Some(gate),
        )
        .await
        .unwrap();
    drop(ack);
    let next = journal
        .append("next", SaveMode::Delta, &turn("second"), &[])
        .await
        .unwrap();
    assert_eq!(next, 2);
    assert_eq!(journal.load().unwrap().unwrap().transcript.entries.len(), 2);
}

#[tokio::test]
async fn legacy_snapshot_with_only_a_stale_empty_tail_starts_at_the_checkpoint_successor() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("session-1");
    fs::create_dir(&root).unwrap();
    fs::write(
        root.join(snapshot_name(10)),
        serde_json::to_vec(&turn("base")).unwrap(),
    )
    .unwrap();
    fs::write(root.join(segment_name(3)), b"NJ01").unwrap();
    let journal = SessionJournal::shared(dir.path(), "session-1");
    assert_eq!(
        journal
            .append("new", SaveMode::Delta, &turn("new"), &[])
            .await
            .unwrap(),
        11
    );
    assert!(root.join(segment_name(11)).exists());
    assert_eq!(journal.load().unwrap().unwrap().transcript.entries.len(), 2);
    assert!(journal.compact_pending().unwrap());
}

#[tokio::test]
async fn legacy_snapshot_keeps_only_missing_terminal_attempts_from_surviving_segments() {
    use nuo_protocol::{
        RequestUsageKey, RequestUsageRecord, RequestUsageSource, RequestUsageStatus,
    };
    let (journal, dir) = journal();
    let settled = |turn, total_tokens| RequestUsageRecord {
        key: RequestUsageKey {
            session_id: "session-1".into(),
            turn,
            ..Default::default()
        },
        status: RequestUsageStatus::Completed,
        source: RequestUsageSource::Reported,
        total_tokens,
        ..Default::default()
    };
    let mut previous = turn("before");
    previous.request_usage_records = vec![settled(1, 10), settled(2, 20)].into();
    let mut stale = settled(3, 0);
    stale.status = RequestUsageStatus::InFlight;
    journal
        .append("previous", SaveMode::FullRewrite, &previous, &[stale])
        .await
        .unwrap();
    let mut snapshot = turn("snapshot");
    snapshot.request_usage_records = vec![settled(2, 30)].into();
    // A pre-checkpoint gap is legal because legacy cleanup reclaimed some
    // segments independently of the surviving effect-bearing segments.
    fs::write(
        journal.dir.join(snapshot_name(5)),
        serde_json::to_vec(&snapshot).unwrap(),
    )
    .unwrap();
    let old_stage = journal
        .dir
        .join(snapshot_name(6))
        .with_extension("json.tmp");
    fs::write(&old_stage, b"interrupted").unwrap();
    let other = journal.dir.join("snap-unknown.json.tmp");
    fs::write(&other, b"keep").unwrap();
    drop(journal);
    let journal = SessionJournal::shared(dir.path(), "session-1");
    assert!(!old_stage.exists());
    assert!(other.exists());
    assert!(journal.compact_pending().unwrap());
    let state = journal.load().unwrap().unwrap();
    assert_eq!(
        state.request_usage_records.records(),
        &[settled(1, 10), settled(2, 30)]
    );
    assert_eq!(state.transcript.entries.len(), 1);
    assert_eq!(journal.durable_seq(), 5);
}
