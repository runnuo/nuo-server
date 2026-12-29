//! Conditional owner updates and read-only local snapshots.

use super::{PersistenceHandle, read_local_kv_prefix};
use nuo_host::paths::Dirs;

fn instance(root: &std::path::Path) -> Dirs {
    Dirs {
        config_dir: root.join("config"),
        data_dir: root.to_path_buf(),
        state_dir: root.join("state"),
        cache_dir: root.join("cache"),
        runtime_dir: None,
    }
}

#[tokio::test]
async fn two_handles_can_only_claim_each_version_once_and_reopen_sees_the_winner() {
    let temp = tempfile::tempdir().unwrap();
    let dirs = instance(temp.path());
    let key = "schedule:v1:patrol";
    let first = PersistenceHandle::spawn(dirs.db_file(), None);
    let second = PersistenceHandle::spawn(dirs.db_file(), None);
    let mut version = None;
    for generation in 0..4 {
        let a = format!(r#"{{"owner":"a","n":{generation}}}"#);
        let b = format!(r#"{{"owner":"b","n":{generation}}}"#);
        let (left, right) = tokio::join!(
            first.compare_exchange_kv(key.into(), version.clone(), a.clone()),
            second.compare_exchange_kv(key.into(), version.clone(), b.clone())
        );
        let (left, right) = (left.unwrap(), right.unwrap());
        assert_ne!(left, right);
        version = Some(if left { a } else { b });
        assert_eq!(first.with_reader(|r| r.get_kv(key)).unwrap(), version);
        let json = second
            .with_reader(|r| r.get_json::<serde_json::Value>(key))
            .unwrap()
            .unwrap();
        assert_eq!(json["n"], generation);
    }
    drop((first, second));
    let restarted = PersistenceHandle::spawn(dirs.db_file(), None);
    restarted.ensure_ready().unwrap();
    assert_eq!(restarted.with_reader(|r| r.get_kv(key)).unwrap(), version);
}

#[tokio::test]
async fn expectations_compare_exact_text_and_never_fall_back_to_upsert() {
    let temp = tempfile::tempdir().unwrap();
    let db = PersistenceHandle::spawn(temp.path().join("nuo.db"), None);
    let key = "lease";
    assert!(
        !db.compare_exchange_kv(key.into(), Some(String::new()), "no".into())
            .await
            .unwrap()
    );
    assert_eq!(db.with_reader(|r| r.get_kv(key)).unwrap(), None);
    let current = r#"{"owner":"A"}"#;
    assert!(
        db.compare_exchange_kv(key.into(), None, current.into())
            .await
            .unwrap()
    );
    for expected in [
        None,
        Some(r#"{"owner":"a"}"#.into()),
        Some(r#"{ "owner": "A" }"#.into()),
    ] {
        assert!(
            !db.compare_exchange_kv(key.into(), expected, "wrong".into())
                .await
                .unwrap()
        );
    }
    assert_eq!(
        db.with_reader(|r| r.get_kv(key)).unwrap().as_deref(),
        Some(current)
    );
    assert!(
        db.compare_exchange_kv(key.into(), Some(current.into()), current.into())
            .await
            .unwrap()
    );
}

#[test]
fn local_snapshot_does_not_create_or_migrate_a_database() {
    let temp = tempfile::tempdir().unwrap();
    let dirs = instance(&temp.path().join("absent"));
    assert!(
        read_local_kv_prefix(&dirs, "schedule:v1:")
            .unwrap()
            .is_empty()
    );
    assert!(!dirs.data_dir.exists());
    let dirs = instance(temp.path());
    std::fs::write(dirs.db_file(), b"").unwrap();
    assert!(read_local_kv_prefix(&dirs, "schedule:v1:").is_err());
    assert_eq!(std::fs::metadata(dirs.db_file()).unwrap().len(), 0);
    assert_eq!(temp.path().read_dir().unwrap().count(), 1);
}

#[tokio::test]
async fn offline_and_live_readers_share_fresh_literal_prefix_snapshots() {
    let temp = tempfile::tempdir().unwrap();
    let dirs = instance(temp.path());
    let db = PersistenceHandle::spawn(dirs.db_file(), None);
    for key in [
        "schedule:v1:two",
        "schedule:v1:one",
        "Schedule:v1:other",
        "schedule:v10:other",
        "a_%:key",
        "a001:key",
    ] {
        db.set_kv(key.into(), "v1".into()).await.unwrap();
    }
    let exact =
        crate::db::read_local_kv_keys(&dirs, ["schedule:v1:on".into(), "schedule:v1:two".into()])
            .unwrap();
    assert_eq!(exact.len(), 1);
    assert_eq!(exact["schedule:v1:two"], "v1");
    let prefix = "schedule:v1:";
    let mut expected = vec![
        ("schedule:v1:one".to_string(), "v1".to_string()),
        ("schedule:v1:two".to_string(), "v1".to_string()),
    ];
    assert_eq!(
        db.with_reader(|r| r.kv_with_prefix(prefix)).unwrap(),
        expected
    );
    assert_eq!(read_local_kv_prefix(&dirs, prefix).unwrap(), expected);
    assert_eq!(
        crate::db::read_local_kv_keys_with_prefix(&dirs, prefix).unwrap(),
        vec!["schedule:v1:one".to_string(), "schedule:v1:two".to_string()]
    );
    assert_eq!(
        db.with_reader(|r| r.kv_keys_with_prefix("a_%:")).unwrap(),
        vec!["a_%:key".to_string()]
    );
    assert_eq!(
        db.with_reader(|r| r.list_kv_keys_with_prefix("a_%:"))
            .unwrap(),
        vec!["a_%:key".to_string()]
    );
    assert_eq!(
        db.with_reader(|r| r.list_kv_keys_with_prefix(prefix))
            .unwrap(),
        vec!["schedule:v1:two".to_string(), "schedule:v1:one".to_string()]
    );
    assert_eq!(
        read_local_kv_prefix(&dirs, "a_%:").unwrap(),
        vec![("a_%:key".to_string(), "v1".to_string())]
    );
    db.set_kv(expected[0].0.clone(), "v2".into()).await.unwrap();
    expected[0].1 = "v2".into();
    assert_eq!(read_local_kv_prefix(&dirs, prefix).unwrap(), expected);
    drop(db);
    assert_eq!(read_local_kv_prefix(&dirs, prefix).unwrap(), expected);
}

#[tokio::test]
async fn cas_with_archive_writes_and_prunes_atomically_and_rolls_back_on_mismatch() {
    let temp = tempfile::tempdir().unwrap();
    let dirs = instance(temp.path());
    let db = PersistenceHandle::spawn(dirs.db_file(), None);
    let hot = "schedule:v1:survey";
    let prefix = "schedule:archive:v1:survey:";

    // Mismatched CAS must not write archive entries.
    assert!(
        !db.compare_exchange_kv_with_archive(
            hot.into(),
            Some("stale".into()),
            "v1".into(),
            vec![(format!("{prefix}00000000000000000001"), "a1".into())],
            Some((prefix.into(), 2)),
        )
        .await
        .unwrap()
    );
    assert!(read_local_kv_prefix(&dirs, prefix).unwrap().is_empty());

    // Initial insert + archive entries beyond retention cap (keep = 2) prunes oldest.
    assert!(
        db.compare_exchange_kv_with_archive(
            hot.into(),
            None,
            "v1".into(),
            vec![
                (format!("{prefix}00000000000000000001"), "a1".into()),
                (format!("{prefix}00000000000000000002"), "a2".into()),
                (format!("{prefix}00000000000000000003"), "a3".into()),
            ],
            Some((prefix.into(), 2)),
        )
        .await
        .unwrap()
    );
    assert_eq!(
        db.with_reader(|r| r.get_kv(hot)).unwrap().as_deref(),
        Some("v1")
    );
    assert_eq!(
        read_local_kv_prefix(&dirs, prefix).unwrap(),
        vec![
            (format!("{prefix}00000000000000000002"), "a2".into()),
            (format!("{prefix}00000000000000000003"), "a3".into()),
        ]
    );
}
