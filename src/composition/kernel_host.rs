//! The application plane's kernel host: the product's implementations of the
//! ports the runtime (`nuo-agent`) needs but must not resolve itself.
//!
//! - [`ProductRoles`] resolves a role *declaration* from the global `roles.toml`
//!   registry.
//!
//! This adapter keeps the kernel's vocabulary free of `roles.toml`, without
//! adding behaviour.

use std::sync::Arc;

use nuo_agent::{CatalogMaintenance, KernelHost, RoleCatalog};
use nuo_agent_tools::memory::{RecalledMemory, RoleMemory};
use nuo_plugin_host::roles::AgentDefinitionRegistry;
use nuo_protocol::ResolvedAgentDefinition;

/// Role plugin packages from `$XDG_CONFIG_HOME/nuo-server/roles/<id>/role.toml`.
#[derive(Default)]
pub struct ProductRoles;

impl ProductRoles {
    pub fn new() -> Self {
        Self
    }
}

impl RoleCatalog for ProductRoles {
    fn declaration(&self, role: &str) -> Option<ResolvedAgentDefinition> {
        AgentDefinitionRegistry::load_one(role)
    }
}

/// A session may change roles. Resolve storage from the admitted scope.
pub struct ProductRoleMemory {
    session: Arc<nuo_persistence::thread::ThreadSession>,
    dirs: nuo_host::paths::Dirs,
    stores: std::sync::Mutex<
        std::collections::HashMap<String, Arc<crate::memory::dialogue::DialogueMemory>>,
    >,
}
impl ProductRoleMemory {
    fn store(&self, key: &str) -> Result<Arc<crate::memory::dialogue::DialogueMemory>, String> {
        let role = key.split(':').next().unwrap_or_default();
        let mut stores = self.stores.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(store) = stores.get(role) {
            return Ok(store.clone());
        }
        let store = Arc::new(crate::memory::dialogue::DialogueMemory::open(
            &self.dirs, role,
        )?);
        stores.insert(role.into(), store.clone());
        Ok(store)
    }
}

#[async_trait::async_trait]
impl RoleMemory for ProductRoleMemory {
    async fn recall_current(
        self: Arc<Self>,
        query: &str,
        limit: usize,
    ) -> Result<Vec<RecalledMemory>, String> {
        let Some((id, m, root)) = self.session.role_binding().await else {
            return Ok(Vec::new());
        };
        let Some(key) = super::retrieval::scope(&m, &id, root.as_deref()) else {
            return Ok(Vec::new());
        };
        let query = query.to_owned();
        let reinforce = m
            .memory
            .is_some_and(|p| p.write == nuo_protocol::AgentMemoryWrite::Turn);
        tokio::task::spawn_blocking(move || self.lookup(&key, &query, limit, reinforce))
            .await
            .map_err(|e| e.to_string())?
    }
    fn profile(&self, key: &str) -> Result<Option<String>, String> {
        self.store(key)?.profile(key)
    }
    fn record(
        &self,
        role: &str,
        session_id: Option<&str>,
        prompt: &str,
        response: &str,
        update_profile: bool,
    ) -> Result<(), String> {
        self.store(role)?
            .record_turn(role, session_id, prompt, response, update_profile)
            .map(|_| ())
            .map_err(|error| format!("failed to record dialogue: {error}"))
    }

    fn recall(&self, role: &str, query: &str, limit: usize) -> Result<Vec<RecalledMemory>, String> {
        self.lookup(role, query, limit, false)
    }
}

impl ProductRoleMemory {
    fn lookup(
        &self,
        role: &str,
        query: &str,
        limit: usize,
        reinforce: bool,
    ) -> Result<Vec<RecalledMemory>, String> {
        let now_s = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_secs() as i64)
            .unwrap_or(0);
        let store = self.store(role)?;
        let hits = if reinforce {
            store.recall(role, query, limit)
        } else {
            store.lookup(role, query, limit, false)
        };
        hits.map(|memories| {
            memories
                .into_iter()
                .map(|(memory, score)| RecalledMemory {
                    id: memory.id,
                    role: memory.role,
                    user_prompt: memory.user_prompt,
                    role_response: memory.role_response,
                    // The kernel wants an age, not the store's two
                    // timestamps: converting here keeps the host's clock
                    // convention out of the contract.
                    age_s: now_s.saturating_sub(memory.created_at_s).max(0),
                    score,
                })
                .collect()
        })
        .map_err(|error| format!("failed to recall memory: {error}"))
    }
}

/// The product's catalog maintenance.
///
/// The engine sees the provider's `ModelCatalogEtag` and asks; the work —
/// refresh the connection's models, re-derive the fitted-model overlay, prune
/// favourites that no longer exist — is product policy over product stores, so
/// it lives here rather than in the kernel.
pub struct ProductCatalogMaintenance(
    nuo_persistence::db::PersistenceHandle,
    crate::providers::quota_cache::QuotaCache,
);

impl CatalogMaintenance for ProductCatalogMaintenance {
    fn catalog_changed(
        &self,
        connection_id: String,
        etag: String,
    ) -> futures::future::BoxFuture<'static, bool> {
        let db = self.0.clone();
        Box::pin(async move {
            let outcome = nuo_model_routing::routing::refresh_connection_models_for_etag(
                &connection_id,
                &etag,
            )
            .await;
            if outcome.changed {
                nuo_model_routing::routing::sync_fitted_model_registry();
                nuo_model_routing::routing::prune_stale_models_on_disk(&db);
            }
            for failure in outcome.failures {
                tracing::warn!(
                    connection_id = %failure.connection,
                    error = %failure.message,
                    refused = failure.refused,
                    "model catalog ETag refresh failed"
                );
            }
            outcome.changed
        })
    }

    fn picker_snapshot(&self) -> Option<nuo_protocol::ProviderPickerSnapshot> {
        let config = nuo_persistence::config::Config::load();
        let usage = crate::providers::ProviderState {
            database: self.0.clone(),
            quotas: self.1.clone(),
        };
        Some(crate::handlers::handlers_provider::build_live_picker_state(
            &config, &usage,
        ))
    }
}

/// Unattended execution is a server session capability. The gates have
/// already rejected disabled tools, denied scopes and forbidden commands.
fn authorize(
    access: nuo_authorization::permission_policy::ToolAccess<'_>,
) -> nuo_authorization::permission_policy::Authorization {
    if access.unattended || (!access.one_off && (access.safe_without_target || access.granted)) {
        nuo_authorization::permission_policy::Authorization::Allow
    } else {
        nuo_authorization::permission_policy::Authorization::Ask
    }
}

/// The host every agent in this process is built with.
///
/// One call site, so an agent cannot be assembled with the null host by
/// accident: the workspace is the only variable.
pub fn kernel_host(
    session: Arc<nuo_persistence::thread::ThreadSession>,
    security: Arc<crate::security::workspace::WorkspaceSecurityStore>,
    quotas: crate::providers::quota_cache::QuotaCache,
    db: nuo_persistence::db::PersistenceHandle,
) -> KernelHost {
    KernelHost::new(Arc::new(ProductRoles::new()))
        .with_supervised_input(
            nuo_host::supervised::input_supervision()
                == nuo_host::supervised::InputSupervision::Supervised,
        )
        .with_workspace(Arc::new(nuo_workspace::local::LocalWorkspace::default()))
        .with_tool_policy(authorize)
        .with_spend_policy(Arc::new(crate::hosting::agent_adapters::ServerSpendPolicy(
            db.clone(),
        )))
        .with_workspace_trust(Arc::new(
            crate::hosting::agent_adapters::ServerWorkspaceTrust(security),
        ))
        .with_memory(Arc::new(ProductRoleMemory {
            session,
            dirs: nuo_host::paths::get(),
            stores: Default::default(),
        }))
        .with_catalog(Arc::new(ProductCatalogMaintenance(db, quotas)))
}

#[cfg(test)]
mod authorization_tests {
    use super::authorize;
    use nuo_authorization::permission_policy::{Authorization, ToolAccess};

    #[test]
    fn broad_grants_do_not_cover_one_off_confirmations() {
        let mut access = ToolAccess {
            tool: "execute_command",
            unattended: false,
            safe_without_target: false,
            granted: false,
            one_off: false,
        };
        assert_eq!(authorize(access), Authorization::Ask);
        access.granted = true;
        assert_eq!(authorize(access), Authorization::Allow);
        access.one_off = true;
        assert_eq!(authorize(access), Authorization::Ask);
        access.unattended = true;
        assert_eq!(authorize(access), Authorization::Allow);
    }
}
