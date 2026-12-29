//! Owner operations resolve the same immutable thread policy as model recall.
//! Never accept storage keys, role files, workspace paths or manifests over IPC.
use super::dialogue::{DialogueMemory, current_time_s};
use nuo_host::paths::Dirs;
use nuo_protocol::ThreadAgentSnapshot;
use nuo_protocol::knowledge::memory::{Reply, Request, scope};
use std::path::PathBuf;

type Binding = (String, ThreadAgentSnapshot, Option<PathBuf>);
pub(crate) const UNBOUND: &str = "session has no matching memory binding";

pub(crate) fn execute(dirs: &Dirs, binding: &Binding, request: &Request) -> Result<Reply, String> {
    request.validate()?;
    let (id, manifest, root) = binding;
    if id != request.session() || manifest.role_id != request.role() {
        return Err(UNBOUND.into());
    }
    let policy = manifest.memory.as_ref().ok_or(UNBOUND)?;
    let key = scope(manifest, id, root.as_deref()).ok_or(UNBOUND)?;
    let memory = DialogueMemory::open(dirs, &manifest.role_id)?;
    let reply = memory.store.transaction(|tx| {
        let now = current_time_s();
        if let Request::Retain { seconds, .. } = request {
            tx.set_retention(&key, *seconds)?;
        }
        let mut removed = tx.purge_expired(&key, now)?;
        let mut exchanges = vec![];
        let mut profile = vec![];
        let mut next = None;
        match request {
            Request::Status { .. } | Request::Retain { .. } => {}
            Request::Delete { id, .. } => removed += tx.delete_exchange(&key, id)?,
            Request::Clear { .. } => removed += tx.erase_scope(&key)?,
            Request::Export { after, limit, .. } => {
                (exchanges, next) = tx.export_exchanges(&key, after.as_deref(), *limit)?;
                if after.is_none() {
                    profile = tx.profile(&key, now)?;
                }
            }
        }
        let (entries, profile_count) = tx.visible_counts(&key, now)?;
        Ok(Reply {
            scope: policy.scope,
            role: manifest.role_id.clone(),
            retention_seconds: tx.retention(&key)?,
            entries,
            profile_count,
            removed,
            exchanges,
            profile,
            next,
        })
    })?;
    // A repeated deletion also retries a previous cache cleanup failure.
    if reply.removed != 0 || matches!(request, Request::Delete { .. } | Request::Clear { .. }) {
        memory.invalidate(&key)?;
    }
    Ok(reply)
}

#[cfg(test)]
mod tests {
    use super::*;
    use nuo_host::paths::PathsOverride;
    use nuo_protocol::{AgentMemoryPolicy, AgentMemoryScope, AgentMemoryWrite};

    #[test]
    fn project_binding_prevents_cross_scope_exports_and_deletes() {
        let tmp = tempfile::tempdir().unwrap();
        let dirs = Dirs::resolve(&PathsOverride {
            data_dir: Some(tmp.path().join("data")),
            cache_dir: Some(tmp.path().join("cache")),
            ..Default::default()
        });
        let mut m = ThreadAgentSnapshot::developer();
        m.memory = Some(AgentMemoryPolicy {
            scope: AgentMemoryScope::Project,
            write: AgentMemoryWrite::Turn,
            strategy: "hybrid".into(),
            profile: true,
        });
        let binding = |path: &str| ("s".to_owned(), m.clone(), Some(tmp.path().join(path)));
        let a = binding("a");
        let b = binding("b");
        let key = scope(&m, "s", a.2.as_deref()).unwrap();
        let memory = DialogueMemory::open(&dirs, &m.role_id).unwrap();
        let turn = memory
            .record_turn(&key, Some("s"), "I prefer tea", "ok", true)
            .unwrap()
            .unwrap();
        let export = Request::Export {
            session: "s".into(),
            role: m.role_id.clone(),
            limit: 1,
            after: None,
        };
        let mut stale = a.clone();
        stale.0 = "different".into();
        assert!(execute(&dirs, &stale, &export).is_err());
        stale.0 = "s".into();
        stale.2 = None;
        assert!(execute(&dirs, &stale, &export).is_err());
        assert!(execute(&dirs, &b, &export).unwrap().exchanges.is_empty());
        let delete = |confirm| Request::Delete {
            session: "s".into(),
            role: m.role_id.clone(),
            id: turn.id.clone(),
            confirm,
        };
        assert!(execute(&dirs, &a, &delete(false)).is_err());
        assert_eq!(execute(&dirs, &b, &delete(true)).unwrap().removed, 0);
        assert_eq!(execute(&dirs, &a, &export).unwrap().profile_count, 1);
        assert_eq!(execute(&dirs, &a, &delete(true)).unwrap().removed, 2);
        assert!(memory.recall(&key, "tea", 1).unwrap().is_empty());
        assert!(memory.profile(&key).unwrap().is_none());
    }

    #[test]
    fn exported_escaped_text_fits_the_native_control_frame() {
        use nuo_protocol::wire::{MAX_WIRE_FRAME_SIZE, Wire};
        let tmp = tempfile::tempdir().unwrap();
        let dirs = Dirs::resolve(&PathsOverride {
            data_dir: Some(tmp.path().join("data")),
            cache_dir: Some(tmp.path().join("cache")),
            ..Default::default()
        });
        let mut m = ThreadAgentSnapshot::developer();
        m.memory = Some(AgentMemoryPolicy {
            scope: AgentMemoryScope::Role,
            write: AgentMemoryWrite::Turn,
            strategy: "hybrid".into(),
            profile: false,
        });
        let memory = DialogueMemory::open(&dirs, &m.role_id).unwrap();
        let text = "\"".repeat(2_200_000);
        for prompt in ["first", "second"] {
            memory
                .record_turn(&m.role_id, Some("s"), prompt, &text, false)
                .unwrap();
        }
        let request = Request::Export {
            session: "s".into(),
            role: m.role_id.clone(),
            limit: 50,
            after: None,
        };
        let page = execute(&dirs, &("s".into(), m, None), &request).unwrap();
        assert_eq!(page.exchanges.len(), 1);
        assert_eq!(page.next.as_deref(), Some(page.exchanges[0].id.as_str()));
        let frame = Wire::ControlReply {
            request_id: u64::MAX,
            ok: true,
            thread_id: None,
            error: None,
            code: None,
            payload: Some(serde_json::to_string(&page).unwrap()),
        };
        assert!(serde_json::to_vec(&frame).unwrap().len() < MAX_WIRE_FRAME_SIZE);
    }
}
