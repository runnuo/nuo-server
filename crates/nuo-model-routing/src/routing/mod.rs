//! Resolve a server session's model route using persisted connections and the discovery cache.
//!
//! The server composition root supplies catalog discovery and channel factories through
//! `nuo-model-routing`. This module applies server preferences to the returned metadata
//! and hands a selected Provider to the agent. Desktop owns its own selection logic.
mod derive;
mod picker;
mod sync;

pub use derive::{
    DerivationInputs, derive_channel, derive_entries, derive_entry, effective_availability,
    effective_availability_with_rules, resolve_credential, route_models,
};
use picker::active_model_id_for_entry;
pub use picker::{
    build_picker_state, build_picker_state_with_rules, channel_model_info, prune_stale_models,
    prune_stale_models_on_disk,
};
pub use sync::{
    ConnectionUpdate, RoutingSyncFailureEntry, RoutingSyncOutcome,
    refresh_connection_models_for_etag, sync_connection_routes, sync_fitted_model_registry,
    sync_remote_routes, sync_remote_routes_streaming,
};

use crate::CredentialHost;
use crate::catalog::ProviderEntry;
use nuo_persistence::config::{Config, Credentials, RemoteCatalogCache};
use nuo_persistence::connection_usage::ConnectionUsage;
use nuo_persistence::connections::Connections;
use nuo_persistence::model_providers::ModelProviders;
use nuo_persistence::route_settings::RouteSettingsStore;

#[cfg(test)]
pub(crate) mod tests;

/// The stores the catalog derives from.
///
/// Every field is host-owned state: connections, the discovery cache, route
/// overrides, static credentials, the user's provider declarations, and the
/// credential host dynamic sources read through. This struct is the catalog's
/// single point of I/O — a derivation receives borrowed views of it and resolves
/// nothing on its own.
pub struct Stores {
    pub connections: Connections,
    pub instances: Connections,
    pub cache: RemoteCatalogCache,
    pub routes: RouteSettingsStore,
    pub creds: Credentials,
    pub providers: ModelProviders,
    pub credentials: CredentialHost,
}

impl Stores {
    pub fn load() -> Self {
        let connections = Connections::load();
        let providers = ModelProviders::load();
        // Populate the provider registry from the declarations we just read:
        // the value that was loaded is the value the registry serves, so the two
        // cannot disagree.
        if let Err(error) = crate::sync_user_declared_providers(&providers) {
            tracing::warn!(%error, "could not refresh the provider registry");
        }
        Self {
            instances: connections.clone(),
            connections,
            cache: RemoteCatalogCache::load(),
            routes: RouteSettingsStore::for_discovery(
                &nuo_persistence::db::PersistenceHandle::for_instance(
                    &nuo_host::paths::get(),
                    None,
                ),
            ),
            creds: Credentials::load(),
            providers,
            credentials: credential_host(),
        }
    }

    /// The borrowed view every derivation takes.
    pub fn inputs(&self) -> DerivationInputs<'_> {
        DerivationInputs {
            cache: &self.cache,
            routes: &self.routes,
            creds: &self.creds,
            providers: &self.providers,
            credentials: &self.credentials,
        }
    }
}

/// Where this process keeps OAuth credentials.
///
/// The catalog is application-plane policy (it resolves product state by design)
/// and so is the only place here that names a path. `nuo-server` builds the
/// same host for the server's own flows; the duplication collapses when the
/// catalog moves to the application plane.
pub(crate) fn credential_host() -> CredentialHost {
    let paths = nuo_host::paths::get();
    CredentialHost::file_backed(paths.auth_file(), paths.state_dir.join("machine_id"))
}

pub fn default_connection_id(config: &Config) -> &str {
    &config.default_connection
}

pub fn default_provider_id(config: &Config) -> &str {
    default_connection_id(config)
}

/// The effective default connection name.
pub fn effective_default_connection_id(config: &Config, stores: &Stores) -> String {
    stores
        .connections
        .effective_default(&config.default_connection)
        .map(|p| p.name.clone())
        .unwrap_or_default()
}

pub fn effective_default_provider_id(config: &Config, stores: &Stores) -> String {
    effective_default_connection_id(config, stores)
}

/// Configuration-only check. Do not instantiate a provider or fetch a catalog.
pub fn default_route_check(config: &Config) -> nuo_protocol::plugin::readiness::DefaultRoute {
    use nuo_protocol::plugin::readiness::DefaultRoute;
    let stores = Stores::load();
    let Some(connection) = stores
        .connections
        .effective_default(&config.default_connection)
    else {
        return DefaultRoute::NoConnection;
    };
    let entry = derive_entry(connection, &stores.inputs());
    let Some(model) = active_model_id_for_entry(config, &entry, &ConnectionUsage::default()) else {
        return DefaultRoute::NoModel;
    };
    let Some(channel) = entry.channels.iter().find(|c| c.model == model) else {
        return DefaultRoute::NoModel;
    };
    if !channel.key_ready() {
        return DefaultRoute::MissingCredential;
    }
    if !effective_availability(
        connection,
        &model,
        channel.remote.as_ref(),
        &stores.providers,
    )
    .0
    .usable
    {
        return DefaultRoute::Unavailable;
    }
    DefaultRoute::Configured
}

pub fn build_routes() -> Vec<ProviderEntry> {
    let stores = Stores::load();
    derive_entries(&stores.connections, &stores.inputs())
}

/// Resolve one owner-approved destination. A picker may substitute a default
/// channel. A scheduled prompt must never leave on such a substitution.
pub fn workflow_channel(
    route: &nuo_persistence::config::AppRoute,
    connection: &nuo_persistence::connections::Connection,
    inputs: &DerivationInputs<'_>,
    rules: &[nuo_protocol::ModelAvailabilityRule],
) -> Option<crate::catalog::Channel> {
    if connection.name != route.connection
        || connection.provider != route.provider
        || connection.auth.is_negotiated()
        || !route_models(connection, inputs.cache, inputs.providers).contains(&route.model)
    {
        return None;
    }
    let channel = derive_channel(connection, &route.model, inputs).ok()?;
    let endpoint = nuo_protocol::ApiRoot::parse(&route.endpoint)
        .ok()?
        .append("chat/completions");
    if channel.model != route.model
        || !matches!(&channel.transport, crate::catalog::Transport::OpenAiChatCompletions { base_url, .. } if base_url == &endpoint)
        || !channel.key_ready()
        || !workflow_limits_cover_declarations(connection, inputs, &channel)
        || channel.transport.headers().iter().any(|(k, _)| {
            matches!(
                k.trim().to_ascii_lowercase().as_str(),
                "host"
                    | "authorization"
                    | "proxy-authorization"
                    | "content-length"
                    | "transfer-encoding"
            )
        })
    {
        return None;
    }
    // Interactive scope overrides cannot silently override an upstream
    // account restriction on an unattended run.
    let (availability, overridden) = effective_availability_with_rules(
        connection,
        &route.model,
        channel.remote.as_ref(),
        inputs.providers,
        rules,
    );
    (availability.usable && !overridden).then_some(channel)
}

// Interactive settings may reduce a local working window. They cannot lower
// a spending reservation: the remote service still accepts the larger size.
// Require an actual declared window instead of the generic unknown-model size.
fn workflow_limits_cover_declarations(
    connection: &nuo_persistence::connections::Connection,
    inputs: &DerivationInputs<'_>,
    channel: &crate::catalog::Channel,
) -> bool {
    let model = &channel.model;
    let remote = inputs.cache.remote_metadata_for(&connection.name, model);
    let declared = inputs
        .providers
        .get(&connection.provider)
        .and_then(|p| p.find_included(model));
    let local = connection.models.find_included(model);
    let baseline = crate::model_provider_spec(&connection.provider).and_then(|p| {
        p.baselines
            .iter()
            .find(|m| m.id == model)
            .map(|m| m.context_window)
    });
    let Some(context) = [
        baseline,
        remote.and_then(|m| m.context_window),
        declared.and_then(|m| m.context_window),
        local.and_then(|m| m.context_window),
    ]
    .into_iter()
    .flatten()
    .max() else {
        return false;
    };
    let output = [
        remote.and_then(|m| m.max_output_tokens),
        declared.and_then(|m| m.max_output_tokens),
        local.and_then(|m| m.max_output_tokens),
    ]
    .into_iter()
    .flatten()
    .max();
    let caps = channel.capabilities();
    context > 0
        && caps.context_window >= context
        && caps
            .max_output_tokens
            .is_none_or(|size| size as usize >= output.map_or(context, |n| n as usize))
}

/// Effective provider plus resolved UI/wire tunings produced by routing one
/// concrete `(connection, model, thread_tunings)` selection.
pub struct ResolvedRouteSelection {
    pub provider: std::sync::Arc<dyn nuo_protocol::Provider>,
    pub effort: Option<String>,
    pub thinking: Option<bool>,
}

pub fn build_provider_for(
    config: &Config,
    id: &str,
) -> Option<std::sync::Arc<dyn nuo_protocol::Provider>> {
    build_provider_for_model(config, id, config.default_model.as_deref(), None)
}

pub fn build_provider_for_model(
    config: &Config,
    connection_id: &str,
    model_id: Option<&str>,
    session_id: Option<&str>,
) -> Option<std::sync::Arc<dyn nuo_protocol::Provider>> {
    build_provider_for_model_with_rules(config, connection_id, model_id, session_id, &[])
}

pub fn build_provider_for_model_with_rules(
    config: &Config,
    connection_id: &str,
    model_id: Option<&str>,
    session_id: Option<&str>,
    rules: &[nuo_protocol::ModelAvailabilityRule],
) -> Option<std::sync::Arc<dyn nuo_protocol::Provider>> {
    build_route_selection_with_rules(config, connection_id, model_id, session_id, rules, None)
        .map(|resolved| resolved.provider)
}

/// The user's remembered preference for one route — the snapshot a thread takes
/// when it attaches to that route.
///
/// This reads the **route preference** store only; it never consults a derived
/// capability record. Resolution may then fall through to the live catalog
/// default and the framework midpoint, but those declarations are never copied
/// into this value: a preference is only ever what the user explicitly chose.
pub fn route_tunings(connection_id: &str, model_id: &str) -> nuo_protocol::TunableSettings {
    RouteSettingsStore::for_discovery(&nuo_persistence::db::PersistenceHandle::for_instance(
        &nuo_host::paths::get(),
        None,
    ))
    .settings_for(connection_id, model_id)
    .map(|settings| settings.tunings.clone())
    .unwrap_or_default()
}

/// The tuning set governing `(connection_id, model_id)` for a thread's
/// attachment, or `None` when the attachment names some other route
///
/// This is the read half of the attach rule, and the only way an attachment is
/// allowed to reach a channel: a knob chosen on one route must never govern
/// another model the catalog happens to resolve.
fn attached_for<'a>(
    attachment: Option<&'a nuo_persistence::thread::ProviderSelection>,
    connection_id: &str,
    model_id: &str,
) -> Option<&'a nuo_protocol::TunableSettings> {
    attachment
        .filter(|selection| selection.is_route(connection_id, model_id))
        .map(|selection| &selection.tunings)
}

/// The attachment a thread takes when it **acquires** `(connection, model)`
///
/// The one rule, stated once: an attachment already naming this exact route
/// keeps its own snapshot — acquiring a route is a freeze, never a merge, so a
/// knob the thread did not set stays unset rather than silently acquiring a
/// preference another thread chose later. Any other case — no attachment yet,
/// or a move to a different route — snapshots the route's remembered preference.
pub fn attach(
    existing: Option<&nuo_persistence::thread::ProviderSelection>,
    connection_id: &str,
    model_id: &str,
) -> nuo_persistence::thread::ProviderSelection {
    let tunings = attached_for(existing, connection_id, model_id)
        .cloned()
        .unwrap_or_else(|| route_tunings(connection_id, model_id));
    nuo_persistence::thread::ProviderSelection {
        connection: connection_id.to_string(),
        // An empty model id is "no model pinned", not a model named "". Storing
        // the empty string would create an attachment that matches no route and
        // reads as a real choice.
        model: (!model_id.is_empty()).then(|| model_id.to_string()),
        tunings,
    }
}

/// Resolve the channel for `(connection_id, model_id)` with the thread's
/// **attachment**, if it names that route, returning the
/// built `Provider` alongside the server-resolved `(effort, thinking)` pair.
pub fn build_route_selection_with_rules(
    config: &Config,
    connection_id: &str,
    model_id: Option<&str>,
    session_id: Option<&str>,
    rules: &[nuo_protocol::ModelAvailabilityRule],
    attachment: Option<&nuo_persistence::thread::ProviderSelection>,
) -> Option<ResolvedRouteSelection> {
    let (entry_id, channel) =
        resolve_channel_with_rules(config, connection_id, model_id, rules, attachment)?;
    let caps = channel.capabilities();
    let effort = channel
        .effective_effort(&caps)
        .map(|effort| effort.as_str().to_string());
    let thinking = channel.thinking_state(&caps);
    let provider =
        crate::build_provider_for_channel(&channel, &entry_id, connection_id, session_id)?;
    Some(ResolvedRouteSelection {
        provider,
        effort,
        thinking,
    })
}

/// Resolve the effective `(effort, thinking)` pair for `(connection_id,
/// model_id)` with the thread's attachment, if it names that route, without
/// constructing a live `Provider`.
pub fn resolve_effective_tunings(
    config: &Config,
    connection_id: &str,
    model_id: Option<&str>,
    attachment: Option<&nuo_persistence::thread::ProviderSelection>,
) -> (Option<String>, Option<bool>) {
    let Some((_, channel)) =
        resolve_channel_with_rules(config, connection_id, model_id, &[], attachment)
    else {
        return (None, None);
    };
    let caps = channel.capabilities();
    let effort = channel
        .effective_effort(&caps)
        .map(|effort| effort.as_str().to_string());
    let thinking = channel.thinking_state(&caps);
    (effort, thinking)
}

fn resolve_channel_with_rules(
    config: &Config,
    connection_id: &str,
    model_id: Option<&str>,
    rules: &[nuo_protocol::ModelAvailabilityRule],
    attachment: Option<&nuo_persistence::thread::ProviderSelection>,
) -> Option<(String, crate::catalog::Channel)> {
    let stores = Stores::load();
    let entry = derive_entries(&stores.connections, &stores.inputs())
        .into_iter()
        .find(|e| e.id == connection_id)?;
    let wanted = model_id.or(config.default_model.as_deref());
    let connection = stores.connections.get(connection_id);
    // The single server-side availability gate (
    // `[INV-AVAIL-06]`). A route for a model the account may not run is never
    // built, so no client is the only refusal site: TUI, web, server protocol,
    // and session restore all inherit it. `effective_availability` applies the
    // user's sovereign override, so an injected model still resolves.
    let usable = |channel: &&crate::catalog::Channel| {
        let (availability, overridden) = connection.map_or(
            (nuo_protocol::Availability::usable(), false),
            |connection| {
                derive::effective_availability_with_rules(
                    connection,
                    &channel.model,
                    channel.remote.as_ref(),
                    &stores.providers,
                    rules,
                )
            },
        );
        if !availability.usable {
            tracing::warn!(
                connection = %entry.id,
                model = %channel.model,
                status = availability.display_status().unwrap_or("disabled"),
                reason = availability.reason.as_deref().unwrap_or(""),
                "refusing to route a model the provider declared unavailable",
            );
        }
        let _ = overridden;
        availability.usable
    };
    // An explicitly requested model that is declared unavailable is refused
    // rather than silently swapped for another; an unrequested connection falls
    // through to the first model that *is* available, so a catalogue whose head
    // happens to be locked still yields a runnable default.
    let channel = match wanted.and_then(|m| entry.channel_for_model(m)) {
        Some(channel) => usable(&channel).then_some(channel),
        None => entry
            .channels
            .iter()
            .find(usable)
            .or_else(|| entry.default_channel()),
    }?;
    let mut channel = channel.clone();
    // an attachment replaces the route preference for **its own**
    // route, and only for it. Overlaying would let a preference changed in
    // another thread leak into this one for every key the attachment does not
    // happen to carry; the thread is a snapshot, so absence inside it means the
    // catalog / framework default, never "re-read the route". An attachment
    // naming a model the catalog no longer resolves is not applied at all: its
    // knobs were chosen on another route.
    if let Some(tunings) = attached_for(attachment, &entry.id, &channel.model) {
        channel.tunings = tunings.clone();
    }
    Some((entry.id, channel))
}

pub fn resolved_model_name(config: &Config, id: &str) -> Option<String> {
    resolved_model_name_inner(config, id, &ConnectionUsage::default())
}

pub fn resolved_model_name_with_usage(
    config: &Config,
    id: &str,
    usage: &ConnectionUsage,
) -> Option<String> {
    resolved_model_name_inner(config, id, usage)
}

fn resolved_model_name_inner(config: &Config, id: &str, usage: &ConnectionUsage) -> Option<String> {
    build_routes()
        .iter()
        .find(|e| e.id == id)
        .and_then(|entry| active_model_id_for_entry(config, entry, usage))
}

pub fn models_for_connection(_config: &Config, connection_id: &str) -> Vec<String> {
    build_routes()
        .iter()
        .find(|e| e.id == connection_id)
        .map(|entry| entry.channels.iter().map(|c| c.model.clone()).collect())
        .unwrap_or_default()
}

pub fn models_for_provider(config: &Config, provider_id: &str) -> Vec<String> {
    models_for_connection(config, provider_id)
}
