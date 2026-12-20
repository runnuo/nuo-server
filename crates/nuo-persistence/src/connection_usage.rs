//! Connection/model usage telemetry: a database-scoped snapshot flushed to SQLite.
//!
//! The first read loads the SQLite record. Later reads share the owner's
//! snapshot. Deferred spend updates are flushed by a debounced worker.
//! Ordering can fall back to an empty view. Spending decisions require a
//! readable ledger with all counters present.
//!
//! Three maps are persisted:
//! - `connections`: connection id → recency (drives Connections list ordering).
//! - `models`: connection id → (model id → recency) (drives flat Models picker ordering per connection-model pair).
//! - `last_models`: connection id → the model id last activated under it, so a
//!   connection re-opens on the exact model it was left at (not a re-derived
//!   default).

use crate::db::PersistenceHandle;

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};

/// Per-entity usage record. Stored as a JSON object keyed by canonical id
/// (connection id or model id).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageEntry {
    /// Unix epoch milliseconds of the most recent activation. Milliseconds
    /// (not seconds) so two activations within the same second still order
    /// deterministically rather than colliding.
    pub last_used_ms: u64,
    /// Total times the entity was activated. Kept for future tie-breaking and
    /// "most used" views; not used by the current recency sort.
    pub use_count: u64,
    /// Cumulative financial spend on this entity in nano-USD.
    pub spend_nano_usd: u64,
}

/// The on-disk usage map. Serialized under SQLite KV `state:connection_usage`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ConnectionUsage {
    /// Connection id → recency/count. Drives Connections list ordering.
    connections: HashMap<String, UsageEntry>,
    /// (Connection id, Model id) → recency/count. Keyed hierarchically:
    /// connection_id → (model_id → UsageEntry). Drives flat Models picker ordering.
    models: HashMap<String, HashMap<String, UsageEntry>>,
    /// Connection id → the wire model id last activated under it. Restores a
    /// connection's exact model on re-open instead of re-deriving a default.
    last_models: HashMap<String, String>,
}

/// Shared only by handles for a single live database owner. Serialize
/// read/modify/write so concurrent rounds cannot lose a spend increment.
#[derive(Default)]
pub(crate) struct UsageCache {
    snapshot: Option<ConnectionUsage>,
    dirty: bool,
    scheduled: bool,
}

impl UsageCache {
    fn current(&mut self, db: &PersistenceHandle) -> Result<&mut ConnectionUsage, String> {
        if let Some(ref mut data) = self.snapshot {
            return Ok(data);
        }
        let stored = db
            .with_reader(|reader| reader.get_json::<ConnectionUsage>("state:connection_usage"))
            .map_err(|error| format!("cannot read connection usage: {error}"))?;
        Ok(self.snapshot.insert(stored.unwrap_or_default()))
    }
}

impl ConnectionUsage {
    pub fn load_from(db: &PersistenceHandle) -> Result<Self, String> {
        db.usage
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .current(db)
            .cloned()
    }

    /// A picker can omit recency ordering when the ledger is unreadable.
    /// Budget enforcement and writes must propagate the underlying error.
    pub fn for_picker(db: &PersistenceHandle) -> Self {
        Self::load_from(db).unwrap_or_else(|error| {
            tracing::warn!(%error, "connection recency unavailable");
            Self::default()
        })
    }

    /// Record an activation of connection `id`. Bumps `last_used_ms` to now, and
    /// increments `use_count`.
    pub fn record(&mut self, id: &str) {
        let now = now_ms();
        let entry = self.connections.entry(id.to_string()).or_default();
        entry.last_used_ms = entry.last_used_ms.max(now);
        entry.use_count = entry.use_count.saturating_add(1);
    }

    /// Record an activation of `model` under `connection_id`: bumps that
    /// (connection, model) pair's recency/count and pins it as that connection's
    /// last-used model so the connection re-opens on it.
    pub fn record_model(&mut self, connection_id: &str, model: &str) {
        let now = now_ms();
        let entry = self
            .models
            .entry(connection_id.to_string())
            .or_default()
            .entry(model.to_string())
            .or_default();
        entry.last_used_ms = entry.last_used_ms.max(now);
        entry.use_count = entry.use_count.saturating_add(1);
        self.last_models
            .insert(connection_id.to_string(), model.to_string());
    }

    /// The wire model id last activated under `connection_id`, if any. Lets a
    /// connection re-open on the exact model it was left at rather than a
    /// re-derived default.
    pub fn last_model_for(&self, connection_id: &str) -> Option<&str> {
        self.last_models.get(connection_id).map(|m| m.as_str())
    }

    /// Coalesce writes for a single database. The last update is flushed on shutdown.
    pub fn record_spend_deferred(
        db: &PersistenceHandle,
        connection_id: &str,
        model_id: &str,
        nano_usd: u64,
    ) -> Result<(), String> {
        let mut cache = db.usage.lock().unwrap_or_else(|e| e.into_inner());
        cache
            .current(db)?
            .record_spend(connection_id, model_id, nano_usd);
        cache.dirty = true;
        if cache.scheduled {
            return Ok(());
        }
        cache.scheduled = true;
        let writer = db.clone();
        let schedule = std::thread::Builder::new()
            .name("nuo-usage-flush".into())
            .spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(250));
                let mut cache = writer.usage.lock().unwrap_or_else(|e| e.into_inner());
                cache.scheduled = false;
                if let Err(error) = Self::flush(&writer, &mut cache) {
                    tracing::warn!(%error, "connection usage flush failed");
                }
            });
        if let Err(error) = schedule {
            cache.scheduled = false;
            tracing::warn!(%error, "could not schedule usage flush");
            Self::flush(db, &mut cache)?;
        }
        Ok(())
    }
    fn flush(db: &PersistenceHandle, cache: &mut UsageCache) -> Result<(), String> {
        if cache.dirty
            && let Some(data) = &cache.snapshot
        {
            db.set_json_blocking("state:connection_usage", data)
                .map_err(|e| e.to_string())?;
            cache.dirty = false;
        }
        Ok(())
    }
    pub fn flush_if_dirty(db: &PersistenceHandle) -> Result<(), String> {
        Self::flush(db, &mut db.usage.lock().unwrap_or_else(|e| e.into_inner()))
    }

    /// Move both records in one writer transaction, including pending spend.
    /// Acquire the route lock before the usage lock whenever both are needed.
    pub fn rename_in(db: &PersistenceHandle, from: &str, to: &str) -> Result<(), String> {
        let _routes = db.route_mutations.lock().unwrap_or_else(|e| e.into_inner());
        let mut routes = crate::route_settings::RouteSettingsStore::load(db)?;
        let mut cache = db.usage.lock().unwrap_or_else(|e| e.into_inner());
        let mut usage = cache.current(db)?.clone();
        routes.rename_connection(from, to);
        usage.rename_connection(from, to);
        let entries = vec![
            (
                crate::route_settings::KEY.into(),
                serde_json::to_string(&routes).map_err(|e| e.to_string())?,
            ),
            (
                "state:connection_usage".into(),
                serde_json::to_string(&usage).map_err(|e| e.to_string())?,
            ),
        ];
        db.set_entries_blocking(entries)
            .map_err(|e| e.to_string())?;
        cache.snapshot = Some(usage);
        cache.dirty = false;
        Ok(())
    }

    /// Re-key a connection's usage telemetry from `from` to `to` (rename).
    ///
    /// Usage recency is keyed by the connection name, so a rename would
    /// otherwise strand the history under the dead name — the renamed
    /// connection would lose its picker ordering and its last-used model, and
    /// the orphan entry would never be read again.
    pub fn rename_connection(&mut self, from: &str, to: &str) {
        if from == to {
            return;
        }
        if let Some(entry) = self.connections.remove(from) {
            self.connections.insert(to.to_string(), entry);
        }
        if let Some(models) = self.models.remove(from) {
            self.models.insert(to.to_string(), models);
        }
        if let Some(last) = self.last_models.remove(from) {
            self.last_models.insert(to.to_string(), last);
        }
    }

    /// Remove a connection and its associated models usage and last_model pointer.
    pub fn remove_connection(&mut self, id: &str) {
        self.connections.remove(id);
        self.models.remove(id);
        self.last_models.remove(id);
    }

    /// Remove a specific model under a connection from usage telemetry and any last_model pointers targeting it.
    pub fn remove_model(&mut self, connection_id: &str, model: &str) {
        if let Some(models) = self.models.get_mut(connection_id) {
            models.remove(model);
            if models.is_empty() {
                self.models.remove(connection_id);
            }
        }
        if self
            .last_models
            .get(connection_id)
            .is_some_and(|m| m == model)
        {
            self.last_models.remove(connection_id);
        }
    }

    /// Prune stale connections and connection-model pairs. Returns whether any entry was removed.
    pub fn prune(
        &mut self,
        mut is_valid_connection: impl FnMut(&str) -> bool,
        mut is_valid_pair: impl FnMut(&str, &str) -> bool,
    ) -> bool {
        let mut changed = false;

        let prev_conn_len = self.connections.len();
        self.connections.retain(|id, _| is_valid_connection(id));
        if self.connections.len() != prev_conn_len {
            changed = true;
        }

        let prev_models_len = self.models.len();
        self.models.retain(|conn_id, models| {
            if !is_valid_connection(conn_id) {
                return false;
            }
            let prev_inner_len = models.len();
            models.retain(|model_id, _| is_valid_pair(conn_id, model_id));
            if models.len() != prev_inner_len {
                changed = true;
            }
            !models.is_empty()
        });
        if self.models.len() != prev_models_len {
            changed = true;
        }

        let prev_last_len = self.last_models.len();
        self.last_models
            .retain(|conn_id, m| is_valid_connection(conn_id) && is_valid_pair(conn_id, m));
        if self.last_models.len() != prev_last_len {
            changed = true;
        }

        changed
    }

    /// Record financial spend on a connection and model in nano-USD.
    pub fn record_spend(&mut self, connection_id: &str, model_id: &str, nano_usd: u64) {
        let now = now_ms();
        let conn_entry = self
            .connections
            .entry(connection_id.to_string())
            .or_default();
        conn_entry.last_used_ms = now;
        conn_entry.spend_nano_usd = conn_entry.spend_nano_usd.saturating_add(nano_usd);

        let model_map = self.models.entry(connection_id.to_string()).or_default();
        let model_entry = model_map.entry(model_id.to_string()).or_default();
        model_entry.last_used_ms = now;
        model_entry.spend_nano_usd = model_entry.spend_nano_usd.saturating_add(nano_usd);
    }

    /// Return cumulative recorded spend for a connection in nano-USD.
    pub fn connection_spend(&self, connection_id: &str) -> u64 {
        self.connections
            .get(connection_id)
            .map(|e| e.spend_nano_usd)
            .unwrap_or(0)
    }

    /// Reset cumulative spend on a connection to zero.
    pub fn reset_spend(&mut self, connection_id: &str) {
        if let Some(entry) = self.connections.get_mut(connection_id) {
            entry.spend_nano_usd = 0;
        }
    }

    /// Apply a catalog change to the latest snapshot, including spend recorded
    /// since a picker last read its own copy.
    pub fn update(
        db: &PersistenceHandle,
        edit: impl FnOnce(&mut Self) -> bool,
    ) -> Result<bool, String> {
        let mut cache = db.usage.lock().unwrap_or_else(|e| e.into_inner());
        let mut next = cache.current(db)?.clone();
        if !edit(&mut next) {
            return Ok(false);
        }
        db.set_json_blocking("state:connection_usage", &next)
            .map_err(|e| e.to_string())?;
        cache.snapshot = Some(next);
        cache.dirty = false;
        Ok(true)
    }

    /// Recency (epoch ms) of connection `id`, or `0` if never activated.
    pub fn recency_of(&self, id: &str) -> u64 {
        self.connections.get(id).map_or(0, |e| e.last_used_ms)
    }

    /// Recency (epoch ms) of `model` on `connection_id`, or `0` if never activated on that connection.
    pub fn model_recency(&self, connection_id: &str, model: &str) -> u64 {
        self.models
            .get(connection_id)
            .and_then(|m| m.get(model))
            .map_or(0, |e| e.last_used_ms)
    }

    /// Total activation count for connection `id`.
    pub fn count_of(&self, id: &str) -> u64 {
        self.connections.get(id).map_or(0, |e| e.use_count)
    }

    /// Total activation count for `model` on `connection_id`.
    pub fn model_count(&self, connection_id: &str, model: &str) -> u64 {
        self.models
            .get(connection_id)
            .and_then(|m| m.get(model))
            .map_or(0, |e| e.use_count)
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    #[test]
    fn concurrent_spend_and_flush_are_database_scoped() {
        let dir = tempfile::tempdir().unwrap();
        let open = |name: &str| PersistenceHandle::spawn(dir.path().join(name), None);
        let a = open("a.db");
        let b = open("b.db");
        std::thread::scope(|scope| {
            for _ in 0..8 {
                let writer = open("a.db");
                scope.spawn(move || {
                    for _ in 0..32 {
                        ConnectionUsage::record_spend_deferred(&writer, "connection", "model", 1)
                            .unwrap();
                    }
                });
            }
        });
        ConnectionUsage::record_spend_deferred(&b, "connection", "model", 17).unwrap();
        for (db, expected) in [(&a, 256), (&b, 17)] {
            ConnectionUsage::flush_if_dirty(db).unwrap();
            assert_eq!(
                db.reader()
                    .unwrap()
                    .get_json::<ConnectionUsage>("state:connection_usage")
                    .unwrap()
                    .unwrap()
                    .connection_spend("connection"),
                expected
            );
        }
    }

    use super::*;

    #[test]
    fn record_model_isolates_by_connection() {
        let mut usage = ConnectionUsage::default();
        usage.record_model("conn-a", "shared-model");

        assert!(usage.model_recency("conn-a", "shared-model") > 0);
        assert_eq!(usage.model_count("conn-a", "shared-model"), 1);

        // Same model on a different connection MUST NOT be affected.
        assert_eq!(usage.model_recency("conn-b", "shared-model"), 0);
        assert_eq!(usage.model_count("conn-b", "shared-model"), 0);

        // Activating on conn-b records its own timestamp and count.
        usage.record_model("conn-b", "shared-model");
        assert!(usage.model_recency("conn-b", "shared-model") > 0);
        assert_eq!(usage.model_count("conn-b", "shared-model"), 1);
    }

    #[test]
    fn prune_removes_stale_connections_and_pairs() {
        let mut usage = ConnectionUsage::default();
        usage.record("conn-a");
        usage.record("conn-b");
        usage.record_model("conn-a", "model-2");
        usage.record_model("conn-a", "model-1");
        usage.record_model("conn-b", "model-1");

        let changed = usage.prune(
            |conn| conn == "conn-a",
            |conn, model| conn == "conn-a" && model == "model-1",
        );
        assert!(changed);

        assert!(usage.recency_of("conn-a") > 0);
        assert_eq!(usage.recency_of("conn-b"), 0);
        assert!(usage.model_recency("conn-a", "model-1") > 0);
        assert_eq!(usage.model_recency("conn-a", "model-2"), 0);
        assert_eq!(usage.model_recency("conn-b", "model-1"), 0);
        assert_eq!(usage.last_model_for("conn-a"), Some("model-1"));
        assert_eq!(usage.last_model_for("conn-b"), None);
    }

    #[test]
    fn rename_moves_pending_spend_and_preferences_together() {
        use crate::route_settings::RouteSettingsStore;
        let dir = tempfile::tempdir().unwrap();
        let db = PersistenceHandle::spawn(dir.path().join("db"), None);
        RouteSettingsStore::update(&db, |routes| {
            routes
                .settings_for_mut("old", "m")
                .tunings
                .set_thinking(Some(true));
        })
        .unwrap();
        ConnectionUsage::record_spend_deferred(&db, "old", "m", 17).unwrap();
        ConnectionUsage::rename_in(&db.clone(), "old", "new").unwrap();
        let stored: ConnectionUsage = db
            .reader()
            .unwrap()
            .get_json("state:connection_usage")
            .unwrap()
            .unwrap();
        assert_eq!(stored.connection_spend("old"), 0);
        assert_eq!(stored.connection_spend("new"), 17);
        assert_eq!(
            ConnectionUsage::load_from(&db)
                .unwrap()
                .connection_spend("new"),
            17
        );
        let routes = RouteSettingsStore::load(&db).unwrap();
        assert!(routes.settings_for("old", "m").is_none());
        assert!(routes.settings_for("new", "m").is_some());
    }

    #[test]
    fn failed_second_write_rolls_back_route_and_usage_rename() {
        use crate::route_settings::RouteSettingsStore;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("db");
        let db = PersistenceHandle::spawn(path.clone(), None);
        RouteSettingsStore::update(&db, |routes| {
            routes
                .settings_for_mut("old", "m")
                .tunings
                .set_thinking(Some(true));
        })
        .unwrap();
        ConnectionUsage::update(&db, |usage| {
            usage.record_spend("old", "m", 17);
            true
        })
        .unwrap();
        let conn = rusqlite::Connection::open(path).unwrap();
        conn.execute_batch(
            "CREATE TRIGGER reject_usage BEFORE INSERT ON kv_store
            WHEN NEW.key = 'state:connection_usage'
            BEGIN SELECT RAISE(ABORT, 'injected write failure'); END;",
        )
        .unwrap();
        assert!(ConnectionUsage::rename_in(&db, "old", "new").is_err());
        let routes = RouteSettingsStore::load(&db).unwrap();
        assert!(routes.settings_for("old", "m").is_some());
        assert!(routes.settings_for("new", "m").is_none());
        assert_eq!(
            ConnectionUsage::load_from(&db)
                .unwrap()
                .connection_spend("old"),
            17
        );
        let stored: ConnectionUsage = db
            .reader()
            .unwrap()
            .get_json("state:connection_usage")
            .unwrap()
            .unwrap();
        assert_eq!(stored.connection_spend("old"), 17);
    }

    #[test]
    fn corrupt_usage_is_neither_zero_spend_nor_writable() {
        let dir = tempfile::tempdir().unwrap();
        let db = PersistenceHandle::spawn(dir.path().join("db"), None);
        for raw in [
            "{}",
            r#"{"connections":{},"models":{"a":7},"last_models":{}}"#,
            r#"{"connections":{"a":{"last_used_ms":1,"use_count":1}},"models":{},"last_models":{}}"#,
        ] {
            db.set_kv_blocking("state:connection_usage".into(), raw.into())
                .unwrap();
            assert!(ConnectionUsage::load_from(&db).is_err());
            assert!(ConnectionUsage::record_spend_deferred(&db, "a", "b", 10).is_err());
            assert!(ConnectionUsage::rename_in(&db, "a", "b").is_err());
            assert!(ConnectionUsage::update(&db, |_| true).is_err());
            assert_eq!(
                db.reader()
                    .unwrap()
                    .get_kv("state:connection_usage")
                    .unwrap()
                    .as_deref(),
                Some(raw)
            );
        }
    }

    /// A rename carries the connection's recency, its per-model recency, and
    /// its last-used model pointer. Losing `last_models` would reset the
    /// renamed connection to a derived default, silently discarding the user's
    /// last choice.
    #[test]
    fn rename_connection_carries_usage_recency_and_last_model() {
        let mut usage = ConnectionUsage::default();
        usage.record("old");
        usage.record_model("old", "qfmodel");

        usage.rename_connection("old", "new");

        assert_eq!(usage.last_model_for("new"), Some("qfmodel"));
        assert_eq!(
            usage.last_model_for("old"),
            None,
            "no entry under the dead name"
        );
        assert!(
            usage.model_recency("new", "qfmodel") > 0,
            "per-model recency follows the rename"
        );
        assert_eq!(usage.model_recency("old", "qfmodel"), 0);
        assert!(
            usage.recency_of("new") > 0,
            "connection recency follows the rename"
        );
    }

    #[test]
    fn usage_case_only_rename_follows_the_stored_name() {
        let mut usage = ConnectionUsage::default();
        usage.record("qod");
        let before = usage.recency_of("qod");
        usage.rename_connection("qod", "QOD");
        assert_eq!(usage.recency_of("QOD"), before);
        assert_eq!(usage.recency_of("qod"), 0);
    }

    #[test]
    fn test_connection_spend_tracking() {
        let mut usage = ConnectionUsage::default();
        usage.record_spend("gemini-test", "gemini-2.0-flash", 1_500_000); // $0.0015
        assert_eq!(usage.connection_spend("gemini-test"), 1_500_000);

        usage.record_spend("gemini-test", "gemini-2.0-flash", 2_000_000); // +$0.002
        assert_eq!(usage.connection_spend("gemini-test"), 3_500_000);

        usage.reset_spend("gemini-test");
        assert_eq!(usage.connection_spend("gemini-test"), 0);
    }
}
