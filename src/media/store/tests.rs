use super::*;
use serde_json::Value;

const ID: &str = "a1c4fab2-e113-4271-9f6a-2c699c85ff97";
const PROMPT: &str = "private draft for generation";
const GRANT: &str = "[[grants]]\nprovider='studio'\nendpoint='https://studio.example/v1'\n";
const MANIFEST: &str = r#"
id="studio"
root_url="https://studio.example/v1"
[media]
image="paint-1"
"#;

fn setup() -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config");
    fsutil::atomic_write_bytes(
        &config.join("providers/studio/provider.toml"),
        MANIFEST.as_bytes(),
    )
    .unwrap();
    fsutil::atomic_write_bytes(&config.join("media.toml"), GRANT.as_bytes()).unwrap();
    let store = Store::new(dir.path().join("data"), config);
    (dir, store)
}

fn submit() -> Request {
    Request::Submit {
        id: ID.into(),
        provider: "studio".into(),
        kind: Kind::Image,
        prompt: PROMPT.into(),
    }
}

fn status(store: &mut Store) -> Value {
    let view = store.manage(Request::Status { id: ID.into() }).unwrap();
    assert!(!view.contains(PROMPT));
    serde_json::from_str(&view).unwrap()
}

fn dispatch(store: &mut Store) -> Target {
    assert!(!store.manage(submit()).unwrap().contains(PROMPT));
    let Some(Work::Submit(target, prompt)) = store.claim(ID).unwrap() else {
        panic!("expected fresh submission")
    };
    assert_eq!(prompt, PROMPT);
    target
}

#[test]
fn recovery_never_replays_an_uncertain_submission() {
    let (_dir, mut store) = setup();
    store.manage(submit()).unwrap();
    let restart = || Store::new(store.root.clone(), store.config.clone());
    let mut resumed = restart();
    assert_eq!(resumed.pending().unwrap(), [ID]);
    let expected = dispatch(&mut resumed);
    assert!(
        !fs::read_to_string(resumed.jobs().unwrap().join(ID))
            .unwrap()
            .contains(PROMPT)
    );
    // Simulate losing the entire PUT reply. A duplicate owner request and
    // recovery from the checkpoint may only query that same job.
    let mut resumed = restart();
    assert_eq!(resumed.pending().unwrap(), [ID]);
    resumed.manage(submit()).unwrap();
    assert!(matches!(resumed.claim(ID).unwrap(),Some(Work::Poll(t)) if t == expected));
    resumed.manage(Request::Cancel { id: ID.into() }).unwrap();
    let mut resumed = restart();
    assert_eq!(resumed.cancellations().unwrap(), [ID]);
    assert!(matches!(resumed.cancel_target(ID).unwrap(),Some(t) if t == expected));
    resumed.cancelled(ID, true).unwrap();
    assert!(restart().pending().unwrap().is_empty());
    assert_eq!(status(&mut restart())["cancel_confirmed"], true);
}

#[test]
fn terminal_decisions_win_over_late_media_bytes() {
    for (action, expected) in [
        (Request::Cancel { id: ID.into() }, "cancelled"),
        (Request::Revoke { id: ID.into() }, "revoked"),
    ] {
        let (_dir, mut store) = setup();
        let target = dispatch(&mut store);
        assert!(store.can_fetch(ID, &target).unwrap());
        store.manage(action).unwrap();
        assert!(store.cancellations().unwrap().is_empty());
        store.submitted(ID);
        assert_eq!(
            !store.cancellations().unwrap().is_empty(),
            expected == "cancelled"
        );
        store
            .finish(ID, &target, Status::Ready, Some(vec![7; 100]))
            .unwrap();
        assert!(
            store
                .artifacts()
                .list(&Principal::Owner)
                .unwrap()
                .is_empty()
        );
        assert_eq!(status(&mut store)["status"], expected);
        assert!(store.claim(ID).unwrap().is_none());
        assert!(
            store
                .manage(Request::Read {
                    id: ID.into(),
                    offset: 0,
                    limit: 1
                })
                .is_err()
        );
    }
    let (_dir, mut store) = setup();
    store.manage(submit()).unwrap();
    store.manage(Request::Cancel { id: ID.into() }).unwrap();
    assert!(store.claim(ID).unwrap().is_none());
    assert!(!store.has_work());
}

#[test]
fn every_page_requires_the_original_provider_and_live_owner_grant() {
    for change in ["policy", "revision", "missing"] {
        let (_dir, mut store) = setup();
        let target = dispatch(&mut store);
        store
            .finish(ID, &target, Status::Ready, Some(vec![9; 1024]))
            .unwrap();
        let read = |offset| Request::Read {
            id: ID.into(),
            offset,
            limit: 256,
        };
        let page: nuo_protocol::knowledge::artifact::ArtifactPage =
            serde_json::from_str(&store.manage(read(0)).unwrap()).unwrap();
        assert_eq!(page.next_offset, Some(256));
        let policy = store.config.join("media.toml");
        let manifest = store.config.join("providers/studio/provider.toml");
        match change {
            "policy" => fs::remove_file(&policy).unwrap(),
            "revision" => fs::write(&manifest, format!("{MANIFEST}\n# a new revision\n")).unwrap(),
            _ => fs::remove_file(&manifest).unwrap(),
        }
        assert!(store.manage(read(256)).is_err());
        fs::write(&policy, GRANT).unwrap();
        fs::write(&manifest, MANIFEST).unwrap();
        assert!(store.manage(read(256)).is_err());
        assert_eq!(status(&mut store)["status"], "revoked");
        assert!(
            store
                .artifacts()
                .inspect(&Principal::Owner, &page.artifact.id)
                .is_err()
        );
    }
}

#[test]
fn permission_and_expiry_are_checked_before_network_admission() {
    let (_dir, mut store) = setup();
    let policy = store.config.join("media.toml");
    for config in [
        GRANT.repeat(2),
        GRANT.replace("https:", "http:"),
        GRANT.replace("studio.example", "other.example"),
        format!("{GRANT}extra=true\n"),
    ] {
        fs::write(&policy, config).unwrap();
        assert!(store.manage(submit()).is_err());
        assert!(!store.has_work());
    }
    fs::write(&policy, GRANT).unwrap();
    store.manage(submit()).unwrap();
    let mut job = store.load(ID).unwrap().unwrap();
    job.deadline = now();
    store.save(&job).unwrap();
    assert!(store.claim(ID).unwrap().is_none());
    assert_eq!(status(&mut store)["status"], "expired");
    assert!(!store.has_work());
    store.manage(submit()).unwrap();
    assert!(store.claim(ID).unwrap().is_none());
}

#[test]
fn restore_reindexes_readable_jobs_and_rejects_invalid_queued_data() {
    let (_dir, mut store) = setup();
    store.manage(submit()).unwrap();
    let file = store.jobs().unwrap().join(ID);
    let good = fs::read(&file).unwrap();
    let abandoned = file.with_file_name(format!("{ID}.tmp.123.7"));
    let unrelated = file.with_file_name(format!("{ID}.tmp.note"));
    fs::write(&abandoned, &good).unwrap();
    fs::write(&unrelated, b"keep").unwrap();
    fs::write(&file, b"invalid").unwrap();
    let mut resumed = Store::new(store.root, store.config);
    assert!(resumed.pending().unwrap().is_empty());
    assert!(!abandoned.exists());
    assert!(unrelated.exists());
    fs::write(&file, good).unwrap();
    assert_eq!(status(&mut resumed)["status"], "pending");
    assert_eq!(resumed.pending().unwrap(), [ID]);
    let mut job = resumed.load(ID).unwrap().unwrap();
    job.state = State::Queued { prompt: " ".into() };
    job.fingerprint = fingerprint(ID, " ");
    resumed.save(&job).unwrap();
    assert!(resumed.claim(ID).unwrap().is_none());
    assert_eq!(status(&mut resumed)["status"], "failed");
}
