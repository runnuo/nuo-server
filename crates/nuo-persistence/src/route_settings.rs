//! User-owned connection/model preferences in SQLite. Catalog refreshes and
//! cache removal must leave these preferences intact.

pub use crate::config::RouteSettings;
use crate::db::PersistenceHandle;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub(crate) const KEY: &str = "state:route_settings";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RouteSettingsStore {
    connections: BTreeMap<String, BTreeMap<String, RouteSettings>>,
}

impl RouteSettingsStore {
    pub fn load(db: &PersistenceHandle) -> Result<Self, String> {
        db.with_reader(|reader| reader.get_json(KEY))
            .map(Option::unwrap_or_default)
            .map_err(|error| format!("cannot read route settings: {error}"))
    }

    /// Model discovery can continue with default settings while storage is
    /// unavailable. Mutations always read the authoritative record again.
    pub fn for_discovery(db: &PersistenceHandle) -> Self {
        Self::load(db).unwrap_or_else(|error| {
            tracing::warn!(%error, "using default model settings for discovery");
            Self::default()
        })
    }

    /// Serialize edits to the shared map across all handles for this owner.
    pub fn update<T>(
        db: &PersistenceHandle,
        edit: impl FnOnce(&mut Self) -> T,
    ) -> Result<T, String> {
        let _guard = db.route_mutations.lock().unwrap_or_else(|e| e.into_inner());
        let mut routes = Self::load(db)?;
        let result = edit(&mut routes);
        db.set_json_blocking(KEY, &routes)
            .map_err(|error| format!("cannot save route settings: {error}"))?;
        Ok(result)
    }

    /// The reasoning override for one route, if set.
    pub fn settings_for(&self, connection_id: &str, model_id: &str) -> Option<&RouteSettings> {
        self.connections
            .get(connection_id)
            .and_then(|models| models.get(model_id))
    }

    /// Borrow a route's settings mutably, inserting a default entry when
    /// absent, so a caller can set one field without rebuilding the store.
    pub fn settings_for_mut(&mut self, connection_id: &str, model_id: &str) -> &mut RouteSettings {
        self.connections
            .entry(connection_id.to_string())
            .or_default()
            .entry(model_id.to_string())
            .or_default()
    }

    /// Remove one route's entry (the `e` editor's "back to default" path).
    pub fn remove(&mut self, connection_id: &str, model_id: &str) {
        if let Some(models) = self.connections.get_mut(connection_id) {
            models.remove(model_id);
            if models.is_empty() {
                self.connections.remove(connection_id);
            }
        }
    }

    /// Whether any route carries a setting.
    pub fn is_empty(&self) -> bool {
        self.connections.iter().all(|(_, m)| m.is_empty())
    }

    /// Drop every route setting for `connection_id` (connection deletion).
    pub fn remove_connection(&mut self, connection_id: &str) {
        self.connections.remove(connection_id);
    }

    /// Re-key every route setting from `from` to `to` (connection rename).
    ///
    /// These are the user's own per-model effort/thinking choices — state, not
    /// cache — so a rename must carry them. Leaving them under the old name
    /// would silently reset the renamed connection to derived defaults, which
    /// is a user-visible loss of a setting they never touched.
    pub fn rename_connection(&mut self, from: &str, to: &str) {
        if from == to {
            return;
        }
        if let Some(settings) = self.connections.remove(from) {
            self.connections.insert(to.to_string(), settings);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store_with(instance: &str, model: &str, effort: &str) -> RouteSettingsStore {
        let mut store = RouteSettingsStore::default();
        store
            .settings_for_mut(instance, model)
            .tunings
            .set_effort(nuo_protocol::Effort::parse(effort));
        store
    }

    /// A rename carries the user's own per-route effort/thinking choices. These
    /// are state, not cache: dropping them would silently reset the renamed
    /// connection to derived defaults — a user-visible loss of a setting they
    /// never touched.
    #[test]
    fn rename_connection_carries_route_settings() {
        let mut store = RouteSettingsStore::default();
        store
            .settings_for_mut("old", "qfmodel")
            .tunings
            .set_effort(nuo_protocol::Effort::parse("xhigh"));
        store.rename_connection("old", "new");

        assert_eq!(
            store
                .settings_for("new", "qfmodel")
                .and_then(|s| s.tunings.effort())
                .map(|e| e.as_str().to_string())
                .as_deref(),
            Some("xhigh")
        );
        assert!(
            store.settings_for("old", "qfmodel").is_none(),
            "no settings may remain under the old name"
        );
    }

    #[test]
    fn route_case_only_rename_follows_the_stored_name() {
        let mut store = RouteSettingsStore::default();
        store
            .settings_for_mut("qod", "qfmodel")
            .tunings
            .set_effort(nuo_protocol::Effort::parse("low"));
        store.rename_connection("qod", "QOD");
        assert_eq!(
            store
                .settings_for("QOD", "qfmodel")
                .and_then(|s| s.tunings.effort())
                .map(|e| e.as_str().to_string())
                .as_deref(),
            Some("low")
        );
        assert!(store.settings_for("qod", "qfmodel").is_none());
    }

    #[test]
    fn mut_insert_remove_and_empty_semantics() {
        let mut store = RouteSettingsStore::default();
        assert!(store.is_empty());
        store
            .settings_for_mut("p", "m")
            .tunings
            .set_effort(nuo_protocol::Effort::parse("high"));
        assert!(!store.is_empty());
        assert_eq!(
            store
                .settings_for("p", "m")
                .unwrap()
                .tunings
                .effort()
                .map(|e| e.as_str()),
            Some("high")
        );
        store.remove("p", "m");
        assert!(store.is_empty(), "empty inner map must be dropped");
        assert!(store.settings_for("p", "m").is_none());
    }

    #[test]
    fn concurrent_edits_preserve_other_routes() {
        let root = tempfile::tempdir().unwrap();
        let db = PersistenceHandle::spawn(root.path().join("state.db"), None);
        std::thread::scope(|scope| {
            for model in ["a", "b", "c", "d"] {
                let writer = db.clone();
                scope.spawn(move || {
                    RouteSettingsStore::update(&writer, |routes| {
                        routes
                            .settings_for_mut("shared", model)
                            .tunings
                            .set_effort(Some(nuo_protocol::Effort::High));
                    })
                    .unwrap()
                });
            }
        });
        let saved = RouteSettingsStore::load(&db).unwrap();
        assert_eq!(saved.connections["shared"].len(), 4);
        assert_eq!(
            saved.settings_for("shared", "a"),
            store_with("shared", "a", "high").settings_for("shared", "a")
        );
    }

    #[test]
    fn corrupt_settings_cannot_be_overwritten_by_an_edit() {
        let root = tempfile::tempdir().unwrap();
        let db = PersistenceHandle::spawn(root.path().join("state.db"), None);
        assert!(RouteSettingsStore::load(&db).unwrap().is_empty());
        db.set_kv_blocking(KEY.into(), "{".into()).unwrap();
        assert!(RouteSettingsStore::update(&db, |routes| routes.remove("a", "b")).is_err());
        assert_eq!(
            db.reader().unwrap().get_kv(KEY).unwrap().as_deref(),
            Some("{")
        );
    }

    #[test]
    fn reading_settings_leaves_retired_files_and_database_untouched() {
        let root = tempfile::tempdir().unwrap();
        let _sandbox = nuo_host::paths::TestDirsGuard::install(nuo_host::paths::Dirs {
            config_dir: root.path().join("config"),
            data_dir: root.path().join("data"),
            state_dir: root.path().join("state"),
            cache_dir: root.path().join("cache"),
            runtime_dir: None,
        });
        let dirs = nuo_host::paths::get();
        let db = PersistenceHandle::open(&dirs, None).unwrap();
        std::fs::create_dir_all(&dirs.state_dir).unwrap();
        for file in ["route_settings.json", "connection_usage.json"] {
            std::fs::write(dirs.state_dir.join(file), "{}").unwrap();
        }
        assert!(RouteSettingsStore::load(&db).unwrap().is_empty());
        crate::connection_usage::ConnectionUsage::load_from(&db).unwrap();
        for file in ["route_settings.json", "connection_usage.json"] {
            assert_eq!(
                std::fs::read_to_string(dirs.state_dir.join(file)).unwrap(),
                "{}"
            );
        }
        let reader = db.reader().unwrap();
        assert!(reader.get_kv(KEY).unwrap().is_none());
        assert!(reader.get_kv("state:connection_usage").unwrap().is_none());
    }
}
