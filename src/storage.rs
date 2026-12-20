//! Per-server writer shared with services built before the storage startup stage.
//! Looking up the writer never opens a database or blocks a handshake.
use nuo_persistence::db::PersistenceHandle;
use std::sync::{Arc, OnceLock};

#[derive(Clone, Default)]
pub struct ServerStorage(Arc<OnceLock<PersistenceHandle>>);

impl ServerStorage {
    pub fn ready(handle: PersistenceHandle) -> Self {
        Self(Arc::new(OnceLock::from(handle)))
    }

    pub(crate) fn install(&self, handle: PersistenceHandle) -> Result<(), String> {
        handle.ensure_ready()?;
        self.0
            .set(handle)
            .map_err(|_| "server storage already initialized".to_owned())
    }

    pub fn database(&self) -> Result<&PersistenceHandle, String> {
        self.0
            .get()
            .ok_or_else(|| "server storage is not initialized".to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn two_servers_do_not_share_storage_or_replace_a_live_writer() {
        let root = tempfile::tempdir().unwrap();
        let open = |name: &str| PersistenceHandle::spawn(root.path().join(name), None);
        let a = ServerStorage::default();
        let early = a.clone();
        assert!(early.database().is_err());
        a.install(open("first.db")).unwrap();
        let b = ServerStorage::ready(open("second.db"));
        assert!(a.install(b.database().unwrap().clone()).is_err());
        let first = early.database().unwrap();
        first
            .set_kv_blocking("job:test".into(), "first".into())
            .unwrap();
        assert_eq!(
            first
                .reader()
                .unwrap()
                .list_kv_keys_with_prefix("job:")
                .unwrap()
                .len(),
            1
        );
        assert!(
            b.database()
                .unwrap()
                .reader()
                .unwrap()
                .list_kv_keys_with_prefix("job:")
                .unwrap()
                .is_empty()
        );
    }
}
