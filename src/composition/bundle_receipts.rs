//! Bundle receipts describe a past installation. Only the respective hosts
//! can answer whether a member is still installed, admitted or available.

use nuo_host::{fsutil, paths, secure_file};
use nuo_protocol::{BundleReceipt, BundleRequest, package::valid_id};
use std::{fs, path::Path};

pub(crate) fn manage(request: BundleRequest) -> Result<String, String> {
    run(&paths::get().state_dir.join("bundle-receipts"), request)
}

fn error(e: impl std::fmt::Display) -> String {
    e.to_string()
}

fn current(root: &Path, id: &str) -> Result<Option<BundleReceipt>, String> {
    if !valid_id(id) {
        return Err("invalid bundle ID".into());
    }
    let bytes = match secure_file::read_private(&root.join(format!("{id}.json"))) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(error(e)),
    };
    let receipt: BundleReceipt = serde_json::from_slice(&bytes).map_err(error)?;
    receipt.validate()?;
    if receipt.id != id {
        return Err("bundle receipt ID mismatch".into());
    }
    Ok(Some(receipt))
}

fn list(root: &Path) -> Result<String, String> {
    let entries = match root.read_dir() {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok("[]".into()),
        Err(e) => return Err(error(e)),
    };
    let mut receipts = Vec::new();
    for entry in entries {
        let path = entry.map_err(error)?.path();
        if path.extension().is_some_and(|ext| ext == "json")
            && let Some(id) = path.file_stem().and_then(|stem| stem.to_str())
            && let Some(receipt) = current(root, id)?
        {
            receipts.push(receipt);
        }
    }
    receipts.sort_by(|a, b| a.id.cmp(&b.id));
    serde_json::to_string(&receipts).map_err(error)
}

fn run(root: &Path, request: BundleRequest) -> Result<String, String> {
    let _lock = fsutil::FileLock::acquire(root).map_err(error)?;
    let receipt = match request {
        BundleRequest::List => return list(root),
        BundleRequest::Record {
            receipt,
            previous_digest,
        } => {
            receipt.validate()?;
            let existing = current(root, &receipt.id)?;
            if existing.as_ref().map(|r| &r.digest) != previous_digest.as_ref() {
                return Err("bundle receipt changed; review the installation again".into());
            }
            fsutil::atomic_write_json(&root.join(format!("{}.json", receipt.id)), &receipt)?;
            receipt
        }
        BundleRequest::Forget {
            id,
            expected_digest,
        } => {
            let existing = current(root, &id)?.ok_or("bundle receipt not found")?;
            if existing.digest != expected_digest {
                return Err("bundle receipt changed; review it again".into());
            }
            fs::remove_file(root.join(format!("{id}.json"))).map_err(error)?;
            existing
        }
    };
    serde_json::to_string(&receipt).map_err(error)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> BundleReceipt {
        BundleReceipt {
            id: "suite".into(),
            version: "1.0.0".into(),
            digest: "a".repeat(64),
            members: [("study".into(), "b".repeat(64))].into(),
        }
    }

    #[test]
    fn stale_receipts_are_refused_and_forgetting_preserves_members() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("receipts");
        let member = tmp.path().join("study");
        fs::write(&member, "retained").unwrap();
        let mut receipt = sample();
        let record = |receipt: &BundleReceipt, previous_digest| {
            run(
                &root,
                BundleRequest::Record {
                    receipt: receipt.clone(),
                    previous_digest,
                },
            )
        };
        record(&receipt, None).unwrap();
        let previous = receipt.digest.clone();
        receipt.digest = "c".repeat(64);
        receipt.version = "2.0.0".into();
        assert!(record(&receipt, None).is_err());
        record(&receipt, Some(previous.clone())).unwrap();
        let forget = |expected_digest| {
            run(
                &root,
                BundleRequest::Forget {
                    id: receipt.id.clone(),
                    expected_digest,
                },
            )
        };
        assert!(forget(previous).is_err());
        let items: Vec<BundleReceipt> =
            serde_json::from_str(&run(&root, BundleRequest::List).unwrap()).unwrap();
        assert_eq!(items, [receipt.clone()]);
        forget(receipt.digest.clone()).unwrap();
        assert_eq!(run(&root, BundleRequest::List).unwrap(), "[]");
        assert_eq!(fs::read_to_string(member).unwrap(), "retained");
    }

    #[test]
    fn malformed_receipts_are_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let mut values = vec![sample(); 6];
        values[0].id = "../other".into();
        values[1].version = "not-semver".into();
        values[2].digest = "A".repeat(64);
        values[3].members.insert("suite".into(), "b".repeat(64));
        values[4].members.insert("other".into(), "bad".into());
        values[5].members.clear();
        for receipt in values {
            assert!(
                run(
                    tmp.path(),
                    BundleRequest::Record {
                        receipt,
                        previous_digest: None
                    }
                )
                .is_err()
            );
        }
    }
}
