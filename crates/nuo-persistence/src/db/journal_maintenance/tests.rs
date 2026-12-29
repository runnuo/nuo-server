use super::*;
use crate::db::SaveMode;
use crate::thread::{ThreadData, catch_up_projections_for, open_journal};
use crate::workspace_effects::{JournalOp, NewOwnedEffect};
use nuo_host::paths::{Dirs, PathsOverride};
use tempfile::TempDir;

fn instance() -> (TempDir, Dirs) {
    let tmp = tempfile::tempdir().unwrap();
    let dirs = Dirs::resolve(&PathsOverride {
        data_dir: Some(tmp.path().join("data")),
        ..Default::default()
    });
    (tmp, dirs)
}

#[test]
fn status_never_creates_an_instance_or_requires_the_writer_lease() {
    let (_tmp, dirs) = instance();
    assert!(!journal_status(&dirs).unwrap().journal.present);
    assert!(compact_journals_offline(&dirs).is_err());
    assert!(!dirs.data_dir.exists());
    let db = PersistenceHandle::open(&dirs, None).unwrap();
    let root = journal_root(db.db_path());
    fs::create_dir_all(root.join("aliases")).unwrap();
    fs::write(root.join("aliases/test.txt"), "abc").unwrap();
    assert_eq!(journal_status(&dirs).unwrap().journal.auxiliary_bytes, 3);
    assert!(
        compact_journals_offline(&dirs)
            .unwrap_err()
            .contains("lock")
    );
}

#[tokio::test]
async fn offline_checkpoint_reclaims_rewrites_and_is_idempotent() {
    let (_tmp, dirs) = instance();
    let journal = open_journal(&dirs.db_file(), "thread");
    let mut data = ThreadData {
        id: "thread".into(),
        ..Default::default()
    };
    for i in 0..32 {
        data.title = Some(format!("revision {i} {}", "x".repeat(8192)));
        journal
            .append(&i.to_string(), SaveMode::FullRewrite, &data, &[])
            .await
            .unwrap();
    }
    drop(journal);
    let result = compact_journals_offline(&dirs).unwrap();
    assert_eq!(result.compacted_sessions, 1);
    assert_eq!(result.failed_sessions, 0);
    assert_eq!(result.after.segment_files, 0);
    assert!(result.after.checkpoint_bytes > 8192);
    assert!(result.after.logical_bytes() * 20 < result.before.logical_bytes());
    let again = compact_journals_offline(&dirs).unwrap();
    assert_eq!(again.compacted_sessions, 0);
    assert_eq!(again.before, again.after);
    let journal = open_journal(&dirs.db_file(), "thread");
    assert_eq!(journal.durable_seq(), 32);
    assert_eq!(journal.load().unwrap().unwrap().title, data.title);
}

#[tokio::test]
async fn failed_checkpoint_never_displaces_the_previous_backup() {
    let (_tmp, dirs) = instance();
    let db = PersistenceHandle::open(&dirs, None).unwrap();
    let journal = open_journal(db.db_path(), "good");
    let data = ThreadData {
        id: "good".into(),
        ..Default::default()
    };
    journal
        .append("seed", SaveMode::FullRewrite, &data, &[])
        .await
        .unwrap();
    let previous = db
        .perform_storage_maintenance_blocking(1)
        .unwrap()
        .created_journal_backup
        .unwrap();
    let bad = journal_root(db.db_path()).join("damaged");
    fs::create_dir(&bad).unwrap();
    let broken = bad.join("snap-00000000000000000001.json");
    fs::write(&broken, b"broken").unwrap();
    let report = db.perform_storage_maintenance_blocking(1).unwrap();
    assert_eq!(report.journal.unwrap().failed_sessions, 1);
    assert!(report.created_journal_backup.is_none());
    assert!(previous.is_dir());
    assert_eq!(fs::read(broken).unwrap(), b"broken");
}

#[tokio::test]
async fn expiry_survives_checkpoint_and_rebuild_and_never_leads_the_journal() {
    let (_tmp, dirs) = instance();
    let db = PersistenceHandle::open(&dirs, None).unwrap();
    let id = "thread";
    let journal = open_journal(db.db_path(), id);
    let effect = NewOwnedEffect {
        thread_id: id.into(),
        round_id: "r1".into(),
        turn_id: "t1".into(),
        call_id: "call".into(),
        seq: 1,
        tool_name: "edit".into(),
        path: Some("file".into()),
        op: JournalOp::Edit,
        effect_class: "file_bytes".into(),
        before_hash: Some("before".into()),
        after_hash: Some("after".into()),
        irreversible_reason: None,
        created_at_ms: 10,
    };
    db.append_completed_workspace_effect(effect.clone(), 20)
        .await
        .unwrap();
    db.append_workspace_effect(NewOwnedEffect {
        seq: 2,
        call_id: "second".into(),
        ..effect
    })
    .await
    .unwrap();
    // An effects-only journal has no catalog row. That must not block
    // collection for every other session in this instance.
    assert!(crate::thread::all_journals_caught_up(&db).unwrap());
    let data = ThreadData {
        id: id.into(),
        ..Default::default()
    };
    journal
        .append("seed", SaveMode::FullRewrite, &data, &[])
        .await
        .unwrap();
    assert!(!crate::thread::all_journals_caught_up(&db).unwrap());
    assert_eq!(catch_up_projections_for(&db).unwrap(), 1);
    assert!(crate::thread::all_journals_caught_up(&db).unwrap());
    journal.fail_next_append();
    assert!(db.expire_preimages(30, 40).await.is_err());
    assert!(
        db.list_workspace_effects(id.into()).await.unwrap()[0]
            .expired_at_ms
            .is_none()
    );
    assert_eq!(db.expire_preimages(30, 40).await.unwrap(), 1);
    assert_eq!(db.expire_preimages(30, 50).await.unwrap(), 0);
    assert!(journal.compact_pending().unwrap());
    drop(journal);
    // Move just the journal into another instance. No projection survives.
    let (_other, rebuilt) = instance();
    fs::create_dir_all(&rebuilt.data_dir).unwrap();
    fs::rename(journal_root(db.db_path()), journal_root(&rebuilt.db_file())).unwrap();
    let fresh = PersistenceHandle::open(&rebuilt, None).unwrap();
    assert_eq!(catch_up_projections_for(&fresh).unwrap(), 1);
    let effects = fresh.list_workspace_effects(id.into()).await.unwrap();
    assert_eq!(effects.len(), 2);
    assert_eq!(effects[0].expired_at_ms, Some(40));
    assert!(!effects[0].is_undoable());
    assert!(effects[1].expired_at_ms.is_none());
}

#[tokio::test]
async fn startup_reclaims_dormant_segments_without_waiting_for_another_turn() {
    let (_tmp, dirs) = instance();
    let db = PersistenceHandle::open(&dirs, None).unwrap();
    let journal = open_journal(db.db_path(), "idle");
    let mut data = ThreadData {
        id: "idle".into(),
        ..Default::default()
    };
    journal
        .append("one", SaveMode::FullRewrite, &data, &[])
        .await
        .unwrap();
    let root = journal_root(db.db_path()).join("idle");
    let first = root.join("seg-00000000000000000001.log");
    let boundary = fs::metadata(&first).unwrap().len() as usize;
    data.title = Some("latest".into());
    journal
        .append("two", SaveMode::FullRewrite, &data, &[])
        .await
        .unwrap();
    drop(journal);
    // Construct a legacy rotation without allocating a 64 MiB test fixture.
    let bytes = fs::read(&first).unwrap();
    fs::write(&first, &bytes[..boundary]).unwrap();
    fs::write(
        root.join("seg-00000000000000000002.log"),
        &bytes[boundary..],
    )
    .unwrap();
    let report = db.compact_journals_blocking().unwrap();
    assert_eq!(report.before.segment_files, 2);
    assert_eq!(report.compacted_sessions, 1);
    assert_eq!(report.after.segment_files, 0);
    assert_eq!(catch_up_projections_for(&db).unwrap(), 1);
    assert_eq!(
        db.reader()
            .unwrap()
            .get_session("idle")
            .unwrap()
            .unwrap()
            .title,
        data.title
    );
    assert_eq!(
        db.compact_journals_blocking().unwrap().compacted_sessions,
        0
    );
}
