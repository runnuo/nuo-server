//! Rebuild catalog and content projections from the authoritative session journals.

use super::{
    ThreadData, compute_checksum, journal_root, projection, rehydrate_text_blobs_for_projection,
};

/// Rebuild any derived session whose watermark is behind its journal head.
///
/// This is the startup catch-up for a crash between the journal fsync and the
/// projection, or for a shard that was deleted. It is idempotent and safe to
/// run while the server is idle. The projector handles steady-state writes.
pub fn catch_up_projections_for(handle: &crate::db::PersistenceHandle) -> Result<usize, String> {
    let root = journal_root(handle.db_path());
    handle.ensure_ready()?;
    let ids = crate::journal::session_ids(&root)?;
    // Reclaim bodies left by a crash after a terminal deletion.
    crate::journal::sweep_deleted(&root);
    // Repair roots as we go. Keep only child identities and parent links
    // for topological ordering, never every transcript in the store.
    let mut parents = std::collections::HashMap::new();
    let mut repaired = 0;
    let mut failures = 0;
    for id in ids {
        let journal = crate::journal::SessionJournal::shared(&root, &id);
        if journal.is_deleted() {
            continue;
        }
        if let Err(error) = journal.ensure_ready() {
            failures += 1;
            tracing::warn!(session = %id, %error, "cannot open session journal");
            continue;
        }
        let durable = journal.durable_seq();
        if durable == 0 && !journal.has_thread() {
            continue;
        }
        if let Ok(reader) = handle.reader()
            && projection_current(&reader, &journal, &id, durable).unwrap_or(false)
        {
            continue;
        }
        let (data, effects) = match journal.load_with_effects() {
            Ok(result) => result,
            Err(error) => {
                failures += 1;
                tracing::warn!(session = %id, %error, "could not recover session journal");
                continue;
            }
        };
        if journal.is_deleted() || projection::is_deleted(handle, &id) {
            continue;
        }
        if let Some(parent) = data.as_ref().and_then(|d| d.parent_id.clone()) {
            parents.insert(id, parent);
            continue;
        }
        match restore_projection(handle, &id, durable, data, effects) {
            Ok(true) => repaired += 1,
            Ok(false) => {}
            Err(error) => {
                failures += 1;
                tracing::warn!(session = %id, %error, "could not rebuild a derived session");
            }
        }
    }

    let mut depth = std::collections::HashMap::new();
    for id in parents.keys() {
        ancestor_depth(
            id,
            &parents,
            &mut depth,
            &mut std::collections::HashSet::new(),
        );
    }
    let mut children: Vec<_> = parents.into_keys().collect();
    children.sort_by_cached_key(|id| (depth.get(id).copied().unwrap_or(0), id.clone()));
    for id in children {
        match catch_up_single_session(handle, &id) {
            Ok(true) => repaired += 1,
            Ok(false) => {}
            Err(error) => {
                failures += 1;
                tracing::warn!(session = %id, %error, "could not rebuild a derived child session");
            }
        }
    }
    if failures > 0 {
        return Err(format!("could not recover {failures} session journals"));
    }
    Ok(repaired)
}

/// The content shard must contain the effects before publishing the transcript
/// watermark. Otherwise a failed replay can look complete to the next GC.
pub(super) fn restore_projection(
    handle: &crate::db::PersistenceHandle,
    id: &str,
    durable: u64,
    data: Option<ThreadData>,
    effects: Vec<crate::workspace_effects::WorkspaceEffect>,
) -> Result<bool, String> {
    if data.as_ref().is_some_and(|data| data.id != id) {
        return Err("journal belongs to a different session".into());
    }
    let has_effects = !effects.is_empty();
    if has_effects {
        handle
            .replay_workspace_effects_blocking(
                id.to_string(),
                effects,
                data.is_none().then_some(durable),
            )
            .map_err(|error| error.to_string())?;
    }
    if let Some(mut data) = data {
        if let Some(blob_store) = handle.blob_store() {
            rehydrate_text_blobs_for_projection(&mut data, blob_store);
        }
        data.checksum = Some(compute_checksum(&data)?);
        handle
            .save_session_blocking(data, Some(durable))
            .map_err(|error| error.to_string())?;
        return Ok(true);
    }
    Ok(has_effects)
}

/// Cycle-safe recursive ancestor depth over a pending rebuild map.
fn ancestor_depth(
    id: &str,
    parents: &std::collections::HashMap<String, String>,
    memo: &mut std::collections::HashMap<String, usize>,
    visiting: &mut std::collections::HashSet<String>,
) -> usize {
    if let Some(&depth) = memo.get(id) {
        return depth;
    }
    if !visiting.insert(id.to_string()) {
        return 0;
    }
    let depth = match parents.get(id) {
        Some(parent_id) if parents.contains_key(parent_id) => {
            ancestor_depth(parent_id, parents, memo, visiting).saturating_add(1)
        }
        _ => 0,
    };
    visiting.remove(id);
    memo.insert(id.to_string(), depth);
    depth
}

/// Replay a single session's journal into the catalog + owning content shard
/// on demand (runtime self-healing when a disposable shard is deleted or
/// invalidated while the server is running).
///
/// Deliberately avoids calling `handle.reader()` so it can be invoked safely
/// from inside an active `DbReader` without risking reader-pool exhaustion.
pub(crate) fn catch_up_single_session(
    handle: &crate::db::PersistenceHandle,
    session_id: &str,
) -> Result<bool, String> {
    if handle.ensure_ready().is_err() {
        return Ok(false);
    }
    let root = journal_root(handle.db_path());
    if !root.join(session_id).is_dir() {
        return Ok(false);
    }
    let journal = crate::journal::SessionJournal::shared(&root, session_id);
    if journal.is_deleted() {
        return Ok(false);
    }
    journal.ensure_ready()?;
    let durable = journal.durable_seq();
    if durable == 0 && !journal.has_thread() {
        return Ok(false);
    }
    let (data, effects) = journal.load_with_effects()?;
    if journal.is_deleted() || projection::is_deleted(handle, session_id) {
        return Ok(false);
    }
    let repaired = restore_projection(handle, session_id, durable, data, effects)?;
    if repaired {
        tracing::info!(
            session = %session_id,
            seq = durable,
            "self-healed missing/outdated content shard from session journal"
        );
    }
    Ok(repaired)
}

fn projection_current(
    reader: &crate::db::DbReader,
    journal: &crate::journal::SessionJournal,
    id: &str,
    durable: u64,
) -> Result<bool, String> {
    let watermark = if journal.has_thread() {
        if reader.get_session(id).map_err(|e| e.to_string())?.is_none() {
            return Ok(false);
        }
        reader.projection_watermark(id)
    } else {
        reader.content_projection_watermark(id)
    }
    .map_err(|error| error.to_string())?;
    Ok(watermark.is_some_and(|seq| seq >= durable))
}

/// Used as a fail-closed gate before CAS garbage collection: if any
/// journal is still ahead of its derived shard, sweeping `blobs/` would risk
/// deleting authoritative blobs not yet recorded in `thread_blob_refs`.
pub(crate) fn all_journals_caught_up(
    handle: &crate::db::PersistenceHandle,
) -> Result<bool, String> {
    let root = journal_root(handle.db_path());
    let reader = handle
        .reader()
        .map_err(|error| format!("could not open reader to verify catch-up: {error}"))?;
    for id in crate::journal::session_ids(&root)? {
        let journal = crate::journal::SessionJournal::shared(&root, &id);
        if journal.is_deleted() {
            continue;
        }
        journal.ensure_ready()?;
        let durable = journal.durable_seq();
        if durable == 0 && !journal.has_thread() {
            continue;
        }
        if !projection_current(&reader, &journal, &id, durable)? {
            return Ok(false);
        }
    }
    Ok(true)
}
