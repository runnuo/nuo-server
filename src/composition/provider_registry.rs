//! Model channels are registered from installed packages and user declarations.

mod chat;

use nuo_model_routing::catalog::Channel;
use std::sync::Arc;

pub use nuo_model_routing::spec::{ModelProviderSpec, QuotaPort, endpoint_for};

pub use nuo_model_routing::spec::{
    register_user_declared_provider, sync_user_declared_providers, user_declared_provider_spec,
};

pub use nuo_model_routing::model_provider_spec;

// Catalog, quota and inference hooks must consult the same instance trust ledger.
fn plugin_database() -> nuo_persistence::db::PersistenceHandle {
    nuo_persistence::db::PersistenceHandle::for_instance(&nuo_host::paths::get(), None)
}

/// Construct the concrete `Provider` for a [`Channel`].
pub fn build_provider_for_channel(
    channel: &Channel,
    entry_id: &str,
    connection_id: &str,
    session_id: Option<&str>,
) -> Arc<dyn nuo_protocol::Provider> {
    // The composition root is where a conversation's identity is known, so it is
    // where a plugin's state scope is minted: (surface, connection, conversation).
    // Built-in channels need no plugin ledger. Resolve it at most once for
    // a custom channel, including both transport and pipeline admission.
    let writer = std::cell::OnceCell::new();
    let database = || writer.get_or_init(plugin_database).clone();
    let plugin_pipeline = nuo_plugin_host::provider::build_plugin_pipeline(
        database,
        entry_id,
        connection_id,
        session_id,
    );
    let transport_profile =
        nuo_plugin_host::provider::admitted_stream_transport_profile(database, entry_id);
    nuo_model_routing::adapters::build_adapter(
        channel,
        entry_id,
        session_id,
        plugin_pipeline,
        transport_profile,
    )
}

struct NuoProviderFactory;

impl nuo_model_routing::ProviderFactory for NuoProviderFactory {
    fn build_provider_for_channel(
        &self,
        channel: &Channel,
        entry_id: &str,
        connection_id: &str,
        session_id: Option<&str>,
    ) -> Arc<dyn nuo_protocol::Provider> {
        build_provider_for_channel(channel, entry_id, connection_id, session_id)
    }

    fn build_credential_source(
        &self,
        host: &nuo_model_routing::CredentialHost,
        provider_id: &str,
        connection_name: &str,
        auth: &nuo_protocol::ConnectionAuth,
        api_key: nuo_protocol::SecretString,
        dialect: nuo_protocol::ProviderDialect,
    ) -> Arc<dyn nuo_protocol::CredentialSource> {
        build_credential_source(host, provider_id, connection_name, auth, api_key, dialect)
    }
}

struct NuoCatalogDiscovery;

#[async_trait::async_trait]
impl nuo_model_routing::CatalogDiscovery for NuoCatalogDiscovery {
    async fn fetch_remote_catalog(
        &self,
        request: nuo_model_routing::RemoteCatalogRequest<'_>,
        options: nuo_model_routing::RemoteCatalogOptions<'_>,
    ) -> Result<nuo_model_routing::RemoteCatalogUpdate, nuo_protocol::ModelListError> {
        match &request.source {
            nuo_protocol::RemoteCatalogSource::Endpoint(_) => {
                nuo_model_routing::adapters::fetch_remote_catalog(request, options).await
            }
            nuo_protocol::RemoteCatalogSource::Custom(id) => {
                Err(nuo_protocol::ModelListError::BadEndpoint(format!(
                    "no custom catalog handler registered for '{id}'; a surface with its own                      catalog shape declares a `fetch_catalog` hook"
                )))
            }
            nuo_protocol::RemoteCatalogSource::Plugin(plugin_id) => {
                nuo_plugin_host::provider::fetch_plugin_catalog(
                    plugin_id,
                    request.base_url,
                    Some(request.api_key.expose_secret()),
                    &plugin_database(),
                )
                .await
            }
            nuo_protocol::RemoteCatalogSource::None => {
                Err(nuo_protocol::ModelListError::BadEndpoint(
                    "provider declares no remote catalog".to_string(),
                ))
            }
        }
    }
}

/// Build a dynamic or static credential source for one connection.
pub fn build_credential_source(
    host: &nuo_model_routing::CredentialHost,
    provider_id: &str,
    connection_name: &str,
    auth: &nuo_protocol::ConnectionAuth,
    api_key: nuo_protocol::SecretString,
    _dialect: nuo_protocol::ProviderDialect,
) -> std::sync::Arc<dyn nuo_protocol::CredentialSource> {
    let source: Arc<dyn nuo_protocol::CredentialSource> = if auth.is_negotiated() {
        std::sync::Arc::new(nuo_model_routing::auth::OAuthCredentialSource::new(
            host,
            connection_name,
            auth.clone(),
        ))
    } else {
        nuo_protocol::static_credential(api_key)
    };
    // The connection name selects the key. Owner decisions apply to the
    // installed provider, including when several aliases select it.
    chat::bind(provider_id, source)
}

/// Initialize user-declared providers and installed Provider Plugins.
pub fn init() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(init_inner);
}

fn init_inner() {
    nuo_model_routing::register_provider_factory(Box::new(NuoProviderFactory));
    nuo_model_routing::register_catalog_discovery(Box::new(NuoCatalogDiscovery));
    #[cfg(test)]
    nuo_plugin_host::provider::install_manifests(crate::test_support::manifests("tests/fixtures"));
    #[cfg(not(test))]
    {
        if let Err(error) = nuo_model_routing::sync_user_declared_providers(
            &nuo_persistence::model_providers::ModelProviders::load(),
        ) {
            tracing::warn!(%error, "could not load user-declared model providers");
        }
        nuo_plugin_host::provider::init_provider_plugins();
    }
}

/// Query provider usage for a connection through its spec's typed quota port
/// (`[INV-PROV-08]`).
pub async fn fetch_provider_usage(
    provider: &str,
    base_url: &str,
    api_key: &str,
) -> nuo_protocol::ConnectionUsageState {
    fetch_provider_usage_ext(provider, base_url, api_key, None).await
}

/// Query provider usage with optional provider-scoped project metadata.
pub async fn fetch_provider_usage_ext(
    provider: &str,
    base_url: &str,
    api_key: &str,
    project: Option<&str>,
) -> nuo_protocol::ConnectionUsageState {
    let Some(spec) = model_provider_spec(provider) else {
        return nuo_protocol::ConnectionUsageState::Unsupported;
    };
    let Some(port) = spec.quota.clone() else {
        return nuo_protocol::ConnectionUsageState::Unsupported;
    };
    let key = api_key.trim();
    if key.is_empty() {
        return nuo_protocol::ConnectionUsageState::Error("API key is not configured".to_string());
    }
    // A port names a plugin and nothing else, so there is no second dispatch.
    let QuotaPort::Plugin(plugin_id) = port;
    nuo_plugin_host::provider::fetch_plugin_usage(
        &plugin_id,
        base_url,
        key,
        project,
        &plugin_database(),
    )
    .await
}

/// Query provider usage with an explicit HTTP client.
pub async fn fetch_provider_usage_with_client(
    client: &nuo_model_wire::transport::Http,
    port: &QuotaPort,
    base_url: &str,
    api_key: &str,
) -> nuo_protocol::ConnectionUsageState {
    fetch_provider_usage_with_client_ext(client, port, base_url, api_key, None).await
}

/// Query provider usage with an explicit HTTP client and optional project context.
pub async fn fetch_provider_usage_with_client_ext(
    client: &nuo_model_wire::transport::Http,
    port: &QuotaPort,
    base_url: &str,
    api_key: &str,
    project: Option<&str>,
) -> nuo_protocol::ConnectionUsageState {
    let _ = client;
    // Every quota surface is a package's `fetch_usage` hook, so the port names a
    // plugin and nothing else.
    let QuotaPort::Plugin(plugin_id) = port;
    nuo_plugin_host::provider::fetch_plugin_usage(
        plugin_id,
        base_url,
        api_key,
        project,
        &plugin_database(),
    )
    .await
}

#[cfg(test)]
mod tests;
