use super::*;

fn setup() -> (tempfile::TempDir, BackupManager, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let journal = tmp.path().join("journal");
    fs::create_dir_all(journal.join("session")).unwrap();
    let manager = BackupManager::new(tmp.path().join("backups"));
    (tmp, manager, journal)
}

#[test]
fn cut_excludes_future_appends_and_pins_replaced_checkpoint() {
    let (tmp, _, root) = setup();
    let session = root.join("session");
    let seg = session.join("seg-2.log");
    let snap = session.join("snap-1.json");
    fs::write(&seg, b"first").unwrap();
    fs::write(&snap, b"original").unwrap();
    let files = capture(&session).unwrap();
    fs::write(&seg, b"first+second").unwrap();
    fs::remove_file(&snap).unwrap();
    fs::write(&snap, b"upgraded").unwrap();
    let dest = tmp.path().join("snapshot");
    assert!(write_cut(files, &dest, None).unwrap());
    assert_eq!(fs::read(dest.join("seg-2.log")).unwrap(), b"first");
    assert_eq!(fs::read(dest.join("snap-1.json")).unwrap(), b"original");
}

#[test]
fn a_truncated_cut_fails_instead_of_publishing_short_data() {
    let (tmp, _, root) = setup();
    let session = root.join("session");
    let segment = session.join("seg-1.log");
    fs::write(&segment, b"initial").unwrap();
    let files = capture(&session).unwrap();
    fs::write(&segment, b"short").unwrap();
    let result = write_cut(files, &tmp.path().join("snapshot"), None);
    assert_eq!(result.unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
}

#[test]
fn empty_or_missing_journal_keeps_previous_generation_and_deletion_is_terminal() {
    let (_tmp, manager, journal) = setup();
    let session = journal.join("session");
    fs::write(session.join("seg-1.log"), b"discard").unwrap();
    fs::write(session.join("DELETED"), b"deleted").unwrap();
    fs::write(session.join("snap-1.json.tmp"), b"stale").unwrap();
    let only = manager
        .create_journal_snapshot(&journal, 1)
        .unwrap()
        .unwrap();
    assert_eq!(fs::read_dir(only.join("session")).unwrap().count(), 1);
    assert_eq!(fs::read(only.join("session/DELETED")).unwrap(), b"deleted");
    fs::remove_dir_all(&session).unwrap();
    fs::create_dir_all(&session).unwrap();
    assert!(
        manager
            .create_journal_snapshot(&journal, 1)
            .unwrap()
            .is_none()
    );
    fs::remove_dir_all(&journal).unwrap();
    assert!(
        manager
            .create_journal_snapshot(&journal, 1)
            .unwrap()
            .is_none()
    );
    assert_eq!(manager.list_journal_snapshots().unwrap(), [only]);
}

#[test]
fn same_length_replacement_or_damaged_backup_never_poison_a_new_generation() {
    let (_tmp, manager, journal) = setup();
    let name = "session/seg-1.log";
    let mut bytes = vec![1; 80_000];
    fs::write(journal.join(name), &bytes).unwrap();
    let one = manager
        .create_journal_snapshot(&journal, 3)
        .unwrap()
        .unwrap();
    bytes[76_000] = 2;
    fs::write(journal.join(name), &bytes).unwrap();
    let two = manager
        .create_journal_snapshot(&journal, 3)
        .unwrap()
        .unwrap();
    assert_eq!(fs::read(one.join(name)).unwrap()[76_000], 1);
    assert_eq!(fs::read(two.join(name)).unwrap(), bytes);
    fs::write(two.join(name), vec![0; bytes.len()]).unwrap();
    let three = manager
        .create_journal_snapshot(&journal, 3)
        .unwrap()
        .unwrap();
    assert_eq!(fs::read(three.join(name)).unwrap(), bytes);
}

#[cfg(unix)]
#[test]
fn unchanged_files_share_only_backup_inodes_and_survive_pruning() {
    use std::os::unix::fs::MetadataExt;
    let (_tmp, manager, journal) = setup();
    let seg = "session/seg-1.log";
    let snap = "session/snap-2.json";
    fs::write(journal.join(seg), b"unchanged segment").unwrap();
    fs::write(journal.join(snap), b"checkpoint").unwrap();
    let legacy = manager
        .backups_dir()
        .join("nuo_journal_backup_9999999999999_1234abcd");
    fs::create_dir_all(legacy.join("session")).unwrap();
    fs::hard_link(journal.join(snap), legacy.join(snap)).unwrap();

    let one = manager
        .create_journal_snapshot(&journal, 2)
        .unwrap()
        .unwrap();
    let (two, pruned) = manager
        .create_journal_snapshot_with_pruned(&journal, 2)
        .unwrap();
    let two = two.unwrap();
    assert_eq!(pruned, 1);
    assert!(
        !legacy.exists(),
        "clock rollback must not prune the newer backup"
    );
    let inode = |path| fs::metadata(path).unwrap().ino();
    for name in [seg, snap] {
        assert_ne!(inode(journal.join(name)), inode(one.join(name)));
        assert_eq!(inode(one.join(name)), inode(two.join(name)));
    }
    assert_eq!(manager.prune_excess_journal_snapshots(1).unwrap(), 1);
    assert!(!one.exists());
    assert_eq!(fs::read(two.join(seg)).unwrap(), b"unchanged segment");
    assert_eq!(fs::read(two.join(snap)).unwrap(), b"checkpoint");
}

#[cfg(unix)]
#[test]
fn interrupted_staging_is_swept_and_failed_snapshots_do_not_prune() {
    use std::os::unix::fs::symlink;
    let (_tmp, manager, journal) = setup();
    fs::write(journal.join("session/seg-1.log"), b"original").unwrap();
    let good = manager
        .create_journal_snapshot(&journal, 1)
        .unwrap()
        .unwrap();
    let stale = manager
        .backups_dir()
        .join(".tmp_nuo_journal_backup_1_deadbeef");
    let other = manager.backups_dir().join(".tmp_nuo_journal_backup_other");
    fs::create_dir(&stale).unwrap();
    fs::create_dir(&other).unwrap();
    symlink(
        journal.join("session/seg-1.log"),
        journal.join("session/link"),
    )
    .unwrap();
    assert!(manager.create_journal_snapshot(&journal, 1).is_err());
    assert_eq!(manager.list_journal_snapshots().unwrap(), [good]);
    assert!(!stale.exists());
    assert!(other.exists());
    assert_eq!(fs::read_dir(manager.backups_dir()).unwrap().count(), 3);
}

#[tokio::test]
async fn copied_checkpoint_and_tail_recover_after_live_deletion() {
    use crate::{db::SaveMode, journal::SessionJournal, thread::ThreadData};
    let (temp, manager, journal) = setup();
    let live = SessionJournal::shared(&journal, "session");
    let mut data = ThreadData {
        id: "session".to_string(),
        ..ThreadData::default()
    };
    live.append("initial", SaveMode::Delta, &data, &[])
        .await
        .unwrap();
    assert!(live.compact_pending().unwrap());
    data.title = Some("at backup".to_owned());
    live.append("rename", SaveMode::MetadataOnly, &data, &[])
        .await
        .unwrap();
    let snapshot = manager
        .create_journal_snapshot(&journal, 1)
        .unwrap()
        .unwrap();
    live.mark_deleted().await.unwrap();

    let restored = temp.path().join("restored");
    fs::create_dir_all(restored.join("session")).unwrap();
    for file in fs::read_dir(snapshot.join("session")).unwrap() {
        let file = file.unwrap();
        fs::copy(file.path(), restored.join("session").join(file.file_name())).unwrap();
    }
    let recovered = SessionJournal::shared(&restored, "session");
    assert_eq!(recovered.durable_seq(), 2);
    assert_eq!(
        recovered.load().unwrap().unwrap().title.as_deref(),
        Some("at backup")
    );
}
