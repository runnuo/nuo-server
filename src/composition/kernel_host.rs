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
use nuo_plugin_host::roles::RolePluginRegistry;
use nuo_protocol::ResolvedRolePlugin;

/// Role plugin packages from `$XDG_CONFIG_HOME/nuo-server/roles/<id>/role.toml`.
#[derive(Default)]
pub struct ProductRoles;

impl ProductRoles {
    pub fn new() -> Self {
        Self
    }
}

impl RoleCatalog for ProductRoles {
    fn declaration(&self, role: &str) -> Option<ResolvedRolePlugin> {
        RolePluginRegistry::load_one(role)
    }
}

/// The product's role-scoped dialogue memory (`role_memory.db`).
///
/// Opens the store lazily on first use and keeps the handle, which is what the
/// process-global accessor did — the difference is that the kernel now receives
/// it instead of reaching for it.
#[derive(Default)]
pub struct ProductRoleMemory {
    store: std::sync::OnceLock<crate::memory::dialogue::DialogueMemory>,
}

impl ProductRoleMemory {
    fn store(&self) -> Result<&crate::memory::dialogue::DialogueMemory, String> {
        if let Some(store) = self.store.get() {
            return Ok(store);
        }
        let store = nuo_persistence::role_memory::RoleMemoryStore::open_default()
            .map(crate::memory::dialogue::DialogueMemory::new)
            .map_err(|error| format!("failed to open role memory store: {error}"))?;
        Ok(self.store.get_or_init(|| store))
    }
}

impl RoleMemory for ProductRoleMemory {
    fn record(
        &self,
        role: &str,
        session_id: Option<&str>,
        prompt: &str,
        response: &str,
    ) -> Result<(), String> {
        self.store()?
            .record_dialogue(role, session_id, prompt, response)
            .map(|_| ())
            .map_err(|error| format!("failed to record dialogue: {error}"))
    }

    fn recall(&self, role: &str, query: &str, limit: usize) -> Result<Vec<RecalledMemory>, String> {
        let now_s = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_secs() as i64)
            .unwrap_or(0);
        self.store()?
            .recall(role, query, limit)
            .map(|memories| {
                memories
                    .into_iter()
                    .map(|(memory, score)| RecalledMemory {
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
        .with_memory(Arc::new(ProductRoleMemory::default()))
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
