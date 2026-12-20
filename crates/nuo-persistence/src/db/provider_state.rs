//! Host-owned conversation state for Provider Plugins (`provider_plugin_state`).
//!
//! A provider surface that must remember something across turns — a gateway's
//! session id, a per-round request ledger, a sticky route token — keeps it here
//! instead of in a core table shaped after one vendor. The table is keyed by the
//! three facts only the host knows (plugin, connection, conversation); keys and
//! values are opaque to the host, so nothing in the core learns what a surface
//! means by them.
//!
//! Reads go through the reader pool (WAL, no writer serialization); writes go
//! through the single-writer actor like every other mutation.

use rusqlite::{Connection, OptionalExtension, Result, params};

use nuo_protocol::ProviderStateScope;

/// Read one key, or `None` when unset.
pub(crate) fn get(
    conn: &Connection,
    scope: &ProviderStateScope,
    key: &str,
) -> Result<Option<String>> {
    conn.prepare_cached(
        "SELECT value FROM provider_plugin_state \
         WHERE provider_id = ?1 AND connection = ?2 AND thread = ?3 AND key = ?4",
    )?
    .query_row(
        params![scope.provider_id, scope.connection, scope.thread, key],
        |row| row.get(0),
    )
    .optional()
}

/// Write one key, replacing any previous value.
pub(crate) fn set(
    conn: &Connection,
    scope: &ProviderStateScope,
    key: &str,
    value: &str,
) -> Result<()> {
    conn.prepare_cached(
        "INSERT INTO provider_plugin_state (provider_id, connection, thread, key, value, updated_at) \
         VALUES (?1, ?2, ?3, ?4, ?5, strftime('%s','now')) \
         ON CONFLICT(provider_id, connection, thread, key) \
         DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
    )?
    .execute(params![
        scope.provider_id,
        scope.connection,
        scope.thread,
        key,
        value
    ])?;
    Ok(())
}

/// Drop every key one conversation accumulated for one plugin.
///
/// Called when the host forgets a conversation: a surface must not resurrect a
/// session id (or a request ledger) for a thread that no longer exists.
pub fn delete_scope(conn: &Connection, scope: &ProviderStateScope) -> Result<usize> {
    conn.prepare_cached(
        "DELETE FROM provider_plugin_state \
         WHERE provider_id = ?1 AND connection = ?2 AND thread = ?3",
    )?
    .execute(params![scope.provider_id, scope.connection, scope.thread])
}

/// The [`ProviderStateStore`](nuo_protocol::ProviderStateStore) the host exposes
/// to a sandboxed plugin, backed by a live persistence handle.
pub struct PersistenceProviderStateStore {
    handle: crate::db::PersistenceHandle,
}

impl PersistenceProviderStateStore {
    #[must_use]
    pub fn new(handle: crate::db::PersistenceHandle) -> Self {
        Self { handle }
    }
}

impl nuo_protocol::ProviderStateStore for PersistenceProviderStateStore {
    fn get(&self, scope: &ProviderStateScope, key: &str) -> Option<String> {
        // A read failure is reported as "unset" rather than as an error: the ABI
        // has one not-found shape, and a plugin must not distinguish "the store
        // is unavailable" from "nothing was stored" in a way that changes what it
        // sends on the wire. The failure is logged where it happens.
        match self
            .handle
            .with_reader(|reader| reader.get_provider_state(scope, key))
        {
            Ok(value) => value,
            Err(error) => {
                tracing::warn!(%error, "provider plugin state read failed");
                None
            }
        }
    }

    fn set(&self, scope: &ProviderStateScope, key: &str, value: &str) -> Result<(), String> {
        self.handle
            .set_provider_state_blocking(scope.clone(), key.to_string(), value.to_string())
            .map_err(|error| error.to_string())
    }
}
