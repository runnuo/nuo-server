//! Asynchronous queries over the durable thread index.
//! Missing rows are distinct from a failed read.
use crate::db::{ThreadRecord, read_store};
use nuo_protocol::{ThreadFilter, ThreadRoleManifest, WorkspaceBinding};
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
) -> Result<Option<ThreadRoleManifest>, String> {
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
