//! Stage next to the target and publish a complete tree. Keep the displaced
//! directory until both its contents and the private receipt are verified.

use super::{Location, Plan, Snapshot, error};
use nuo_host::fsutil;
use std::{fs, path::Path};

#[cfg(target_os = "linux")]
fn move_new(from: &Path, to: &Path) -> Result<(), String> {
    use rustix::fs::{CWD, RenameFlags, renameat_with};
    renameat_with(CWD, from, CWD, to, RenameFlags::NOREPLACE).map_err(error)
}

#[cfg(not(target_os = "linux"))]
fn move_new(from: &Path, to: &Path) -> Result<(), String> {
    match to.symlink_metadata() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => fs::rename(from, to).map_err(error),
        _ => Err(format!("destination occupied: {}", to.display())),
    }
}

pub(super) fn apply(
    location: &Location,
    previous: Option<&Plan>,
    next: Option<(&Plan, &Snapshot)>,
) -> Result<(), String> {
    let name = &previous
        .or_else(|| next.map(|(plan, _)| plan))
        .ok_or("empty skill change")?
        .name;
    let dest = location.root.join(name);
    let receipt = location.receipt(name);
    fs::create_dir_all(&location.root).map_err(error)?;
    // Keep staging and displaced files outside watched and attested skill directories.
    let staging = tempfile::Builder::new()
        .prefix(".nuo-skill-")
        .tempdir_in(location.root.parent().ok_or("invalid skill root")?)
        .map_err(error)?;
    let incoming = staging.path().join("new").join(name);
    let old = staging.path().join("old").join(name);
    if let Some((plan, snapshot)) = next {
        snapshot.write(&incoming)?;
        if !Snapshot::matches(&incoming, plan) {
            return Err("staged skill failed verification".into());
        }
    }
    if previous.is_some() {
        fs::create_dir(staging.path().join("old")).map_err(error)?;
        move_new(&dest, &old)?;
    }
    let mut published = false;
    let result = (|| {
        if let Some(previous) = previous
            && !Snapshot::matches(&old, previous)
        {
            return Err("skill changed during installation".to_string());
        }
        if let Some((plan, _)) = next {
            move_new(&incoming, &dest)?;
            published = true;
            fsutil::sync_parent(&dest).map_err(error)?;
            let mut record = plan.clone();
            record.instructions.clear();
            record.expected_plan.clear();
            fsutil::atomic_write_json(&receipt, &record)?;
        } else {
            fsutil::sync_parent(&dest).map_err(error)?;
            fs::remove_file(&receipt).map_err(error)?;
        }
        Ok(())
    })();
    if let Err(e) = result {
        if published && let Err(rollback) = move_new(&dest, &incoming) {
            return Err(format!(
                "{e}; rollback failed ({rollback}); recovery at {}",
                staging.keep().display()
            ));
        }
        if previous.is_some()
            && let Err(rollback) = move_new(&old, &dest)
        {
            return Err(format!(
                "{e}; rollback failed ({rollback}); recovery at {}",
                staging.keep().display()
            ));
        }
        return Err(e);
    }
    Ok(())
}
