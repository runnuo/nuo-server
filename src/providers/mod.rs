//! Provider state shared by sessions belonging to one server.
pub(crate) mod grants;
pub mod proxy;
pub mod quota_cache;
pub(crate) mod stream;

use nuo_persistence::{connection_usage::ConnectionUsage, db::PersistenceHandle};

#[derive(Clone)]
pub struct ProviderState {
    pub database: PersistenceHandle,
    pub quotas: quota_cache::QuotaCache,
}

impl ProviderState {
    pub fn load(database: PersistenceHandle) -> Self {
        Self {
            database,
            quotas: Default::default(),
        }
    }

    pub fn prune(&mut self, config: &mut nuo_persistence::config::Config) {
        nuo_model_routing::routing::prune_stale_models(&self.database, config);
    }

    pub fn recency(&self) -> ConnectionUsage {
        ConnectionUsage::for_picker(&self.database)
    }

    pub fn record_activation(&self, connection: &str, model: Option<&str>) -> Result<(), String> {
        ConnectionUsage::update(&self.database, |usage| {
            usage.record(connection);
            if let Some(model) = model {
                usage.record_model(connection, model);
            }
            true
        })?;
        Ok(())
    }

    #[cfg(test)]
    pub fn for_test() -> Self {
        Self::load(crate::test_support::database())
    }
}
