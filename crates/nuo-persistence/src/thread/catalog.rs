//! Asynchronous queries over the durable thread index.
//! Missing rows are distinct from a failed read.
use crate::db::{ThreadRecord, read_store};
use nuo_protocol::{ThreadAgentSnapshot, ThreadFilter, WorkspaceBinding};
use std::collections::HashMap;

pub async fn latest(
    handle: &crate::db::PersistenceHandle,
    filter: ThreadFilter,
) -> Result<Option<String>, String> {
    read_store(handle, move |r| {
        r.latest_session(&filter).map_err(|e| e.to_string())
    })
    .await
}

pub async fn binding(
    handle: &crate::db::PersistenceHandle,
    id: String,
) -> Result<Option<(Option<WorkspaceBinding>, Option<String>)>, String> {
    read_store(handle, move |r| {
        r.lookup_session_workspace(&id).map_err(|e| e.to_string())
    })
    .await
}

pub async fn manifest(
    handle: &crate::db::PersistenceHandle,
    id: String,
) -> Result<Option<ThreadAgentSnapshot>, String> {
    read_store(handle, move |r| {
        r.lookup_session_manifest(&id).map_err(|e| e.to_string())
    })
    .await
}

pub async fn list(
    handle: &crate::db::PersistenceHandle,
    filter: ThreadFilter,
    include_subagents: bool,
) -> Result<Vec<ThreadRecord>, String> {
    read_store(handle, move |r| {
        r.list_sessions(&filter, include_subagents)
            .map_err(|e| e.to_string())
    })
    .await
}

pub async fn by_ids(
    handle: &crate::db::PersistenceHandle,
    ids: Vec<String>,
) -> Result<HashMap<String, ThreadRecord>, String> {
    read_store(handle, move |reader| {
        let mut rows = HashMap::new();
        for id in ids {
            if let Some(row) = reader.get_session(&id).map_err(|e| e.to_string())? {
                rows.insert(id, row);
            }
        }
        Ok(rows)
    })
    .await
}

/// A scheduled resume can precede startup catch-up. Only attempt to project
/// the requested journal, and never seed a new session for an unknown id.
pub async fn for_resume(
    handle: &crate::db::PersistenceHandle,
    id: String,
) -> Result<Option<ThreadRecord>, String> {
    if id.trim().is_empty() || matches!(id.as_str(), "." | "..") || id.contains(['/', '\\', '\0']) {
        return Ok(None);
    }
    let handle = handle.clone();
    tokio::task::spawn_blocking(move || {
        if super::projection::is_deleted(&handle, &id) {
            return Ok(None);
        }
        // Each reader pins a SQLite snapshot. Release it before repair and
        // acquire a fresh snapshot to see the committed projection.
        let lookup = || {
            handle
                .reader()
                .and_then(|r| r.get_session(&id))
                .map_err(|e| e.to_string())
        };
        let row = lookup()?;
        // Keep indexed legacy IDs usable. Only server-generated UUIDs may
        // select a journal directory for on-demand repair.
        if !uuid::Uuid::parse_str(&id).is_ok_and(|uuid| !uuid.is_nil() && uuid.to_string() == id) {
            return Ok(row);
        }
        let dir = super::journal_root(handle.db_path()).join(&id);
        match dir.symlink_metadata() {
            Ok(metadata) if !metadata.is_dir() => return Ok(None),
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(row),
            Err(e) => return Err(e.to_string()),
        }
        if dir
            .join("DELETED")
            .try_exists()
            .map_err(|e| e.to_string())?
        {
            return Ok(None);
        }
        if row.is_some() {
            return Ok(row);
        }
        super::catch_up_single_session(&handle, &id)?;
        if super::projection::is_deleted(&handle, &id) {
            return Ok(None);
        }
        lookup()
    })
    .await
    .map_err(|e| format!("session resume lookup failed: {e}"))?
}

pub async fn children(
    handle: &crate::db::PersistenceHandle,
    parents: Vec<String>,
) -> Result<Vec<ThreadRecord>, String> {
    read_store(handle, move |reader| {
        let mut rows = Vec::new();
        for parent in parents {
            rows.extend(
                reader
                    .list_subagent_sessions(&parent)
                    .map_err(|e| e.to_string())?,
            );
        }
        Ok(rows)
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        db::{PersistenceHandle, SaveMode},
        thread::{ThreadData, open_journal},
    };

    #[tokio::test]
    async fn scheduled_resume_repairs_a_journal_only_session_before_catalog_catch_up() {
        let tmp = tempfile::tempdir().unwrap();
        let db = PersistenceHandle::spawn(tmp.path().join("sessions.db"), None);
        let data = ThreadData::default();
        let id = data.id.clone();
        // Simulate a crash between journal acknowledgement and projection.
        let journal = open_journal(db.db_path(), &id);
        let seq = journal
            .append("seed", SaveMode::FullRewrite, &data, &[])
            .await
            .unwrap();
        assert!(db.reader().unwrap().get_session(&id).unwrap().is_none());
        let row = for_resume(&db, id.clone())
            .await
            .unwrap()
            .expect("missing durable parent");
        assert_eq!(row.id, id);
        assert_eq!(row.origin, "trunk");
        assert_eq!(
            db.reader().unwrap().projection_watermark(&id).unwrap(),
            Some(seq)
        );
        // A terminal marker outranks a stale catalog row.
        journal.mark_deleted().await.unwrap();
        assert!(for_resume(&db, id).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn scheduled_resume_never_creates_or_revives_unknown_or_deleted_sessions() {
        let tmp = tempfile::tempdir().unwrap();
        let db = PersistenceHandle::spawn(tmp.path().join("sessions.db"), None);
        let data = ThreadData::default();
        let id = data.id.clone();
        let dir = crate::thread::journal_root(db.db_path()).join(&id);
        assert!(for_resume(&db, id.clone()).await.unwrap().is_none());
        assert!(!dir.exists());

        let journal = open_journal(db.db_path(), &id);
        journal
            .append("seed", SaveMode::FullRewrite, &data, &[])
            .await
            .unwrap();
        for bad_id in [format!("../journal/{id}"), dir.display().to_string()] {
            assert!(for_resume(&db, bad_id).await.unwrap().is_none());
        }
        crate::thread::projection::mark_deleted(&db, &id);
        assert!(for_resume(&db, id.clone()).await.unwrap().is_none());
        assert!(db.reader().unwrap().get_session(&id).unwrap().is_none());
    }

    #[tokio::test]
    async fn scheduled_resume_keeps_indexed_legacy_ids_without_seeding_a_journal() {
        let tmp = tempfile::tempdir().unwrap();
        let db = PersistenceHandle::spawn(tmp.path().join("sessions.db"), None);
        let id = "legacy-session".to_owned();
        let data = ThreadData {
            id: id.clone(),
            ..Default::default()
        };
        db.save_session(
            data,
            SaveMode::FullRewrite,
            vec![],
            Default::default(),
            None,
        )
        .await
        .unwrap();
        assert_eq!(for_resume(&db, id.clone()).await.unwrap().unwrap().id, id);
        assert!(!crate::thread::journal_root(db.db_path()).join(id).exists());
    }

    #[tokio::test]
    async fn scheduled_resume_rejects_a_mismatched_journal_before_projecting_it() {
        let tmp = tempfile::tempdir().unwrap();
        let db = PersistenceHandle::spawn(tmp.path().join("sessions.db"), None);
        let id = uuid::Uuid::new_v4().to_string();
        let other = ThreadData::default();
        let journal = open_journal(db.db_path(), &id);
        journal
            .append("seed", SaveMode::FullRewrite, &other, &[])
            .await
            .unwrap();
        assert!(
            for_resume(&db, id.clone())
                .await
                .unwrap_err()
                .contains("different session")
        );
        assert!(by_ids(&db, vec![id, other.id]).await.unwrap().is_empty());
    }
}
