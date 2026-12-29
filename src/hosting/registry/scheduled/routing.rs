//! Owner-selected text inference for a scheduled workflow. Resolve from the
//! current catalog after child admission, without switching the parent route.
use super::ThreadRegistry;
use crate::providers::quota_cache::QuotaCache;
use nuo_agent::spawn::ScheduledInference;
use nuo_model_routing::catalog::Transport;
use nuo_model_routing::routing::{Stores, workflow_channel};
use nuo_model_wire::{
    adapters::OpenAiChatCompletionsProvider,
    transport::{Client, NetTransport, direct_client},
};
use nuo_persistence::{
    config::{AppRoute, AppRouting},
    connection_usage::ConnectionUsage,
    db::PersistenceHandle,
};
use nuo_plugin_host::provider_plugins::ProviderPluginRegistry;
use nuo_protocol::{BudgetPeriod, ConnectionBudget, ConnectionUsageState};
use std::sync::{Arc, LazyLock};

// The owner's grant covers one exact destination. Even a same-origin 307
// could otherwise replay the prompt at an unapproved path.
static PINNED_CLIENT: LazyLock<Client> = LazyLock::new(|| {
    let config = netune::ClientConfig::default()
        .with_max_redirects(0)
        .with_request_timeout(None)
        .with_response_head_timeout(Some(Client::new().request_timeout()));
    let transport = NetTransport::from_shared_client(Arc::new(direct_client(config)));
    Client::with_transport(Arc::new(transport))
});

impl ThreadRegistry {
    pub(super) async fn workflow_inference(
        &self,
        policy: &AppRouting,
        route: &AppRoute,
    ) -> Result<Option<ScheduledInference>, String> {
        let state = self
            .shared_provider_usage
            .get()
            .ok_or("no live provider state")?;
        let quotas = state.read().await.quotas.clone();
        let db = self.storage.database()?.clone();
        let route = route.clone();
        let max_nano_per_m = policy.max_nano_per_m;
        let fallback_on_rate_limit = policy.fallback_on_rate_limit;
        tokio::task::spawn_blocking(move || {
            resolve(&route, &quotas, &db, max_nano_per_m, fallback_on_rate_limit)
        })
        .await
        .map_err(|_| "workflow route lookup interrupted".to_owned())
    }
}

fn resolve(
    route: &AppRoute,
    quotas: &QuotaCache,
    db: &PersistenceHandle,
    max_nano_per_m: u64,
    fallback_on_rate_limit: bool,
) -> Option<ScheduledInference> {
    let stores = Stores::load();
    let connection = stores.connections.get(&route.connection)?;
    // Do not let an alias select another surface's credentials, price or hooks.
    // This mode admits declarative surfaces only. A pipeline hook can change
    // the destination, request body or identity after the owner's checks.
    let spec = nuo_model_routing::model_provider_spec(&route.provider)?;
    if spec.id != route.provider
        || ProviderPluginRegistry::load_one(&route.provider).is_some_and(|p| p.requires_admission())
    {
        return None;
    }
    let rules = match quotas.get(&connection.name) {
        Some(ConnectionUsageState::Available(usage)) => usage.model_rules,
        _ => Vec::new(),
    };
    let channel = workflow_channel(route, connection, &stores.inputs(), &rules)?;
    let connection_remaining_nano_usd = match &connection.budget {
        ConnectionBudget::Remote => None,
        ConnectionBudget::Local {
            limit,
            currency,
            period,
        } => {
            // Isolated steps have no conversation ledger. A session-scoped
            // balance cannot safely be inferred from a new empty transcript.
            if !currency.eq_ignore_ascii_case("USD") || *period == BudgetPeriod::Session {
                return None;
            }
            let spent = ConnectionUsage::load_from(db)
                .ok()?
                .connection_spend(&connection.name);
            Some(limit.0.checked_sub(spent)?)
        }
    };
    let Transport::OpenAiChatCompletions {
        base_url,
        dialect,
        user_agent,
        headers,
    } = &channel.transport
    else {
        return None;
    };
    let mut provider = OpenAiChatCompletionsProvider::with_credentials(
        channel.credentials_source(),
        channel.model.clone(),
        base_url,
    )
    .with_id(connection.provider.clone())
    .with_model_capabilities(channel.capabilities())
    .with_dialect(*dialect)
    .with_user_agent(user_agent)
    .with_headers(headers.clone());
    provider.client = PINNED_CLIENT.clone();
    Some(ScheduledInference {
        provider: Arc::new(provider),
        connection_id: connection.name.clone(),
        max_nano_per_m,
        fallback_on_rate_limit,
        connection_remaining_nano_usd,
    })
}
