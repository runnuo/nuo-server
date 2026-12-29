//! Owner-local, daemon-independent signals and read receipts. Producers
//! serialize each read/modify/rename with a companion lock. Topic and
//! receipt readers see complete snapshots without blocking on a writer.
//! Ballot readers hold the same lock as writers through the claim boundary.
//!
//! A topic is a wake-up latch, not a payload queue. Only the latest UUID
//! crosses into scheduling. Repeating a recent ID never reorders the latch.

use nuo_host::{
    fsutil::{self, FileLock},
    paths, secure_file,
};
use nuo_persistence::config::Schedule;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{
    collections::{HashSet, VecDeque},
    fs, io,
    path::{Path, PathBuf},
};
use uuid::Uuid;

mod ballots;
pub(super) use ballots::{
    AgendaAction, AgendaVotes, Ballot, Rating, Ratings, StrategyAction, StrategyVotes, Verdict,
    Verdicts, Vote, Votes, read_decisions,
};
pub(super) const MAX_RATINGS: usize = 64;
pub(super) const MAX_AGENDA_VOTES: usize = 8;

/// Hold the returned guard through the ledger read and the first durable
/// claim so owner decisions cannot cross the boundary they apply to.
pub(super) fn ballot(id: &str) -> Result<Ballot, String> {
    Ballot::open(&paths::get().state_dir, id)
}

const RECENT: usize = 64;
const MAX_BYTES: usize = 16 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Signal {
    topic: String,
    token: Uuid,
    recent: VecDeque<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    id: String,
    attempt: u64,
}

fn valid_event(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

/// A constant prefix avoids reserved device names. Hex preserves case even
/// on case-insensitive filesystems. The instance's state root is host-owned.
fn record_path(root: &Path, kind: &str, name: &str) -> Result<PathBuf, String> {
    if !Schedule::valid_topic(name) {
        return Err("invalid schedule or topic name".into());
    }
    Ok(root
        .join("schedule-signals-v1")
        .join(format!("{kind}-{}.json", hex::encode(name))))
}

fn check_entry(path: &Path, directory: bool) -> Result<(), String> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.to_string()),
    };
    if (directory && !metadata.is_dir()) || (!directory && !metadata.is_file()) {
        return Err("unexpected schedule state file type".into());
    }
    #[cfg(unix)]
    if !directory {
        use std::os::unix::fs::MetadataExt;
        if metadata.nlink() != 1 {
            return Err("unexpected hard link in schedule state".into());
        }
    }
    Ok(())
}

fn lock(path: &Path) -> Result<FileLock, String> {
    check_entry(path.parent().ok_or("invalid schedule state path")?, true)?;
    secure_file::create_private_parent(path).map_err(|e| e.to_string())?;
    // FileLock writes a holder PID, so validate its companion too.
    check_entry(&path.with_extension("json.lock"), false)?;
    FileLock::acquire(path).map_err(|e| e.to_string())
}

fn read<T: DeserializeOwned>(path: &Path) -> Result<Option<T>, String> {
    check_entry(path.parent().ok_or("invalid schedule state path")?, true)?;
    check_entry(path, false)?;
    let bytes = match secure_file::read_private(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.to_string()),
    };
    if bytes.len() > MAX_BYTES {
        return Err("oversized schedule state".into());
    }
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|_| "invalid schedule state JSON".into())
}

fn load_signal(path: &Path, topic: &str) -> Result<Option<Signal>, String> {
    let Some(signal) = read::<Signal>(path)? else {
        return Ok(None);
    };
    let mut unique = HashSet::new();
    if signal.topic != topic
        || signal.token.get_version_num() != 4
        || signal.token.get_variant() != uuid::Variant::RFC4122
        || !(1..=RECENT).contains(&signal.recent.len())
        || !signal
            .recent
            .iter()
            .all(|id| valid_event(id) && unique.insert(id))
    {
        return Err("invalid schedule signal snapshot".into());
    }
    Ok(Some(signal))
}

pub(super) fn emit(topic: &str, event_id: &str) -> Result<Value, String> {
    emit_at(&paths::get().state_dir, topic, event_id)
}

fn emit_at(root: &Path, topic: &str, event_id: &str) -> Result<Value, String> {
    if !valid_event(event_id) {
        return Err("event ID must contain 1–128 ASCII letters, digits, '-' or '_'".into());
    }
    let path = record_path(root, "topic", topic)?;
    let _guard = lock(&path)?;
    let mut recent = match load_signal(&path, topic)? {
        Some(current) if current.recent.iter().any(|id| id == event_id) => {
            return Ok(json!({"topic":topic,"accepted":false,"token":current.token}));
        }
        Some(current) => current.recent,
        None => VecDeque::new(),
    };
    recent.push_front(event_id.to_owned());
    recent.truncate(RECENT);
    let signal = Signal {
        topic: topic.to_owned(),
        token: Uuid::new_v4(),
        recent,
    };
    fsutil::atomic_write_json(&path, &signal)?;
    Ok(json!({"topic":topic,"accepted":true,"token":signal.token}))
}

pub(super) fn latest_sync(topic: &str) -> Result<Option<String>, String> {
    let path = record_path(&paths::get().state_dir, "topic", topic)?;
    load_signal(&path, topic).map(|record| record.map(|r| r.token.to_string()))
}

pub(super) async fn latest(topic: &str) -> Result<Option<String>, String> {
    let topic = topic.to_owned();
    tokio::task::spawn_blocking(move || latest_sync(&topic))
        .await
        .map_err(|e| format!("schedule signal read failed: {e}"))?
}

pub(super) fn read_ack(id: &str) -> Result<u64, String> {
    receipt(&record_path(&paths::get().state_dir, "receipt", id)?, id)
}

fn receipt(path: &Path, id: &str) -> Result<u64, String> {
    match read::<Receipt>(path)? {
        None => Ok(0),
        Some(row) if row.id == id && row.attempt > 0 => Ok(row.attempt),
        Some(_) => Err("invalid schedule read receipt".into()),
    }
}

pub(super) fn acknowledge(id: &str, attempt: u64) -> Result<(), String> {
    acknowledge_at(&paths::get().state_dir, id, attempt)
}

fn acknowledge_at(root: &Path, id: &str, attempt: u64) -> Result<(), String> {
    if attempt == 0 {
        return Err("schedule attempt numbers start at 1".into());
    }
    let path = record_path(root, "receipt", id)?;
    let _guard = lock(&path)?;
    if receipt(&path, id)? < attempt {
        fsutil::atomic_write_json(
            &path,
            &Receipt {
                id: id.to_owned(),
                attempt,
            },
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{sync::Barrier, thread};

    #[test]
    fn replay_preserves_the_latest_token_until_eviction() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let file = record_path(root, "topic", "news").unwrap();
        assert!(load_signal(&file, "news").unwrap().is_none());
        let first = emit_at(root, "news", "Issue_7").unwrap();
        let last = emit_at(root, "news", "issue_7").unwrap();
        assert_ne!(first["token"], last["token"]);
        let replay = emit_at(root, "news", "Issue_7").unwrap();
        assert_eq!(replay["accepted"], false);
        assert_eq!(replay["token"], last["token"]);
        let mut stored = load_signal(&file, "news").unwrap().unwrap();
        assert_eq!(stored.token.to_string(), last["token"]);
        assert_eq!(stored.recent.front().unwrap(), "issue_7");
        // Fill the remaining history in one write to exercise the boundary.
        for n in 2..RECENT {
            stored.recent.push_front(format!("{n:0128}"));
        }
        fsutil::atomic_write_json(&file, &stored).unwrap();
        emit_at(root, "news", "new").unwrap();
        assert_eq!(
            load_signal(&file, "news").unwrap().unwrap().recent.len(),
            RECENT
        );
        let accepted = emit_at(root, "news", "Issue_7").unwrap();
        assert_eq!(accepted["accepted"], true);
        assert_ne!(accepted["token"], first["token"]);
    }

    #[test]
    fn concurrent_emitters_and_receipts_do_not_lose_updates() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let file = record_path(root, "receipt", "news").unwrap();
        assert_eq!(receipt(&file, "news").unwrap(), 0);
        let barrier = Barrier::new(6);
        let accepted = thread::scope(|scope| {
            let workers = (1..=6)
                .map(|attempt| {
                    let barrier = &barrier;
                    scope.spawn(move || {
                        barrier.wait();
                        let reply = emit_at(root, "news", &(attempt % 3).to_string()).unwrap();
                        acknowledge_at(root, "news", attempt).unwrap();
                        reply["accepted"] == true
                    })
                })
                .collect::<Vec<_>>();
            workers
                .into_iter()
                .map(|worker| worker.join().unwrap())
                .filter(|&accepted| accepted)
                .count()
        });
        assert_eq!(accepted, 3);
        for id in ["0", "1", "2"] {
            assert_eq!(emit_at(root, "news", id).unwrap()["accepted"], false);
        }
        acknowledge_at(root, "news", 1).unwrap();
        assert_eq!(receipt(&file, "news").unwrap(), 6);
        assert!(acknowledge_at(root, "news", 0).is_err());
    }

    #[test]
    fn case_sensitive_paths_do_not_interpret_identifiers_as_filenames() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        for invalid in ["", "..", "../../plan", "a/b", "a:b", "x\\y", "\n", "🗂"] {
            assert!(emit_at(root, invalid, "ok").is_err());
            assert!(emit_at(root, "ok", invalid).is_err());
            assert!(acknowledge_at(root, invalid, 1).is_err());
        }
        assert!(emit_at(root, "ok", &"a".repeat(129)).is_err());
        assert_eq!(root.read_dir().unwrap().count(), 0);
        for topic in ["COM1", "com1", "CON", "NUL", "aux"] {
            assert_eq!(emit_at(root, topic, "once").unwrap()["accepted"], true);
        }
    }

    #[test]
    fn malformed_records_are_never_overwritten_by_a_retry() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let file = record_path(root, "topic", "news").unwrap();
        for value in [
            json!({"topic":"other","token":Uuid::new_v4(),"recent":["ok"]}),
            json!({"topic":"news","token":Uuid::nil(),"recent":["ok"]}),
            json!({"topic":"news","token":Uuid::new_v4(),"recent":["dup","dup"]}),
            json!({"topic":"news","token":Uuid::new_v4(),"recent":[]}),
            json!({"topic":"news","token":Uuid::new_v4(),"recent":["bad id"]}),
            json!("x".repeat(MAX_BYTES)),
        ] {
            fsutil::atomic_write_json(&file, &value).unwrap();
            let original = fs::read(&file).unwrap();
            assert!(load_signal(&file, "news").is_err());
            assert!(emit_at(root, "news", "retry").is_err());
            assert_eq!(fs::read(&file).unwrap(), original);
        }
        let receipt_file = record_path(root, "receipt", "news").unwrap();
        fsutil::atomic_write_bytes(&receipt_file, b"{").unwrap();
        assert!(acknowledge_at(root, "news", 2).is_err());
        assert_eq!(fs::read(&receipt_file).unwrap(), b"{");
    }

    #[cfg(unix)]
    #[test]
    fn refuses_symlinked_state_directory_and_companion_lock() {
        use std::os::unix::fs::symlink;
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let outside = tempfile::tempdir().unwrap();
        let file = record_path(root, "topic", "news").unwrap();
        let dir = file.parent().unwrap();
        symlink(outside.path(), dir).unwrap();
        assert!(emit_at(root, "news", "ok").is_err());
        assert!(load_signal(&file, "news").is_err());
        assert_eq!(outside.path().read_dir().unwrap().count(), 0);
        fs::remove_file(dir).unwrap();
        fs::create_dir(dir).unwrap();
        let target = outside.path().join("other");
        fs::write(&target, b"untouched").unwrap();
        symlink(&target, file.with_extension("json.lock")).unwrap();
        assert!(emit_at(root, "news", "ok").is_err());
        assert_eq!(fs::read(target).unwrap(), b"untouched");
    }
}
