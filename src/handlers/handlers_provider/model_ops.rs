//! Model rules, filtering, capability overrides, and favorites.
use crate::providers::ProviderState;
use nuo_agent::Agent;
use nuo_persistence::config::Config;
use nuo_persistence::connections::Connections;
use nuo_persistence::model_providers::ModelProviders;
use nuo_persistence::route_settings::RouteSettingsStore;
use nuo_persistence::thread::ProviderSelection;
use nuo_protocol::model::ModelTargetScope;
use nuo_protocol::{AgentResponse, Provider};
use std::sync::{Arc, RwLock};
use tokio::sync::mpsc;

use super::{ActivateEnv, ProviderEnv, activate, build_live_picker_state};

/// `AgentRequest::IncludeModel` — declare or include a model within a target scope (preset or connection).
pub(crate) async fn include_model(
    config: &mut Config,
    resp_tx: &mpsc::UnboundedSender<AgentResponse>,
    provider_usage: &mut ProviderState,
    scope: ModelTargetScope,
    model: nuo_protocol::model::DeclaredModel,
) {
    match scope {
        ModelTargetScope::Provider(provider_id) => {
            let mut providers = ModelProviders::load();
            let provider = providers.get_or_create_mut(&provider_id);
            provider.exclude.retain(|id| id != &model.id);
            if let Some(pos) = provider.include.iter().position(|m| m.id == model.id) {
                provider.include[pos] = model;
            } else {
                provider.include.push(model);
            }
            if ModelProviders::save(&providers).is_err() {
                tracing::warn!("include_model: could not persist model_providers.toml");
                return;
            }
        }
        ModelTargetScope::Connection(connection_id) => {
            let mut connections = Connections::load();
            let Some(conn) = connections.get_mut(&connection_id) else {
                tracing::warn!(%connection_id, "include_model: unknown connection");
                return;
            };
            conn.models.exclude.retain(|id| id != &model.id);
            if let Some(pos) = conn.models.include.iter().position(|m| m.id == model.id) {
                conn.models.include[pos] = model;
            } else {
                conn.models.include.push(model);
            }
            if connections.save().is_err() {
                tracing::warn!("include_model: could not persist connections.toml");
                return;
            }
        }
    }
    provider_usage.prune(config);
    let _ = resp_tx.send(AgentResponse::ProviderPicker(build_live_picker_state(
        config,
        provider_usage,
    )));
}

/// `AgentRequest::ExcludeModel` — exclude/hide a model within a target scope.
pub(crate) async fn exclude_model(
    config: &mut Config,
    resp_tx: &mpsc::UnboundedSender<AgentResponse>,
    provider_usage: &mut ProviderState,
    scope: ModelTargetScope,
    model_id: String,
) {
    match scope {
        ModelTargetScope::Provider(provider_id) => {
            let mut providers = ModelProviders::load();
            let provider = providers.get_or_create_mut(&provider_id);
            provider.include.retain(|m| m.id != model_id);
            if !provider.exclude.contains(&model_id) {
                provider.exclude.push(model_id);
            }
            if ModelProviders::save(&providers).is_err() {
                tracing::warn!("exclude_model: could not persist model_providers.toml");
                return;
            }
        }
        ModelTargetScope::Connection(connection_id) => {
            let mut connections = Connections::load();
            let Some(conn) = connections.get_mut(&connection_id) else {
                tracing::warn!(%connection_id, "exclude_model: unknown connection");
                return;
            };
            conn.models.include.retain(|m| m.id != model_id);
            if !conn.models.exclude.contains(&model_id) {
                conn.models.exclude.push(model_id);
            }
            if connections.save().is_err() {
                tracing::warn!("exclude_model: could not persist connections.toml");
                return;
            }
        }
    }
    provider_usage.prune(config);
    let _ = resp_tx.send(AgentResponse::ProviderPicker(build_live_picker_state(
        config,
        provider_usage,
    )));
}

/// `AgentRequest::ClearModelRule` — clear explicit inclusion, exclusion, or overrides for a model.
pub(crate) async fn clear_model_rule(
    config: &mut Config,
    resp_tx: &mpsc::UnboundedSender<AgentResponse>,
    provider_usage: &mut ProviderState,
    scope: ModelTargetScope,
    model_id: String,
) {
    match scope {
        ModelTargetScope::Provider(provider_id) => {
            let mut providers = ModelProviders::load();
            if let Some(provider) = providers.model_providers.get_mut(&provider_id) {
                provider.include.retain(|m| m.id != model_id);
                provider.exclude.retain(|m| m != &model_id);
                provider.overrides.remove(&model_id);
                if ModelProviders::save(&providers).is_err() {
                    tracing::warn!("clear_model_rule: could not persist model_providers.toml");
                    return;
                }
            }
        }
        ModelTargetScope::Connection(connection_id) => {
            let mut connections = Connections::load();
            if let Some(conn) = connections.get_mut(&connection_id) {
                conn.models.include.retain(|m| m.id != model_id);
                conn.models.exclude.retain(|m| m != &model_id);
                conn.models.overrides.remove(&model_id);
                if connections.save().is_err() {
                    tracing::warn!("clear_model_rule: could not persist connections.toml");
                    return;
                }
            }
        }
    }
    provider_usage.prune(config);
    let _ = resp_tx.send(AgentResponse::ProviderPicker(build_live_picker_state(
        config,
        provider_usage,
    )));
}

/// `AgentRequest::SetModelCapabilities` — update per-scope model capability overrides.
pub(crate) async fn set_model_capabilities(
    config: &mut Config,
    resp_tx: &mpsc::UnboundedSender<AgentResponse>,
    provider_usage: &mut ProviderState,
    scope: ModelTargetScope,
    model_id: String,
    overrides: nuo_protocol::model::CapabilityOverrides,
) {
    match scope {
        ModelTargetScope::Provider(provider_id) => {
            let mut providers = ModelProviders::load();
            let provider = providers.get_or_create_mut(&provider_id);
            if overrides.is_empty() {
                provider.overrides.remove(&model_id);
            } else {
                provider.overrides.insert(model_id, overrides);
            }
            if ModelProviders::save(&providers).is_err() {
                tracing::warn!("set_model_capabilities: could not persist model_providers.toml");
                return;
            }
        }
        ModelTargetScope::Connection(connection_id) => {
            let mut connections = Connections::load();
            if let Some(conn) = connections.get_mut(&connection_id) {
                if overrides.is_empty() {
                    conn.models.overrides.remove(&model_id);
                } else {
                    conn.models.overrides.insert(model_id, overrides);
                }
                if connections.save().is_err() {
                    tracing::warn!("set_model_capabilities: could not persist connections.toml");
                    return;
                }
            }
        }
    }
    let _ = resp_tx.send(AgentResponse::ProviderPicker(build_live_picker_state(
        config,
        provider_usage,
    )));
}

/// `AgentRequest::EditConnectionModel` — update model tunings and/or
/// capability overrides.
///
/// - `overrides` (`capability_overrides`) are route-intrinsic and always
///   persist to `RouteSettingsStore`.
/// - `effort` / `thinking` are an explicit user choice. When `(connection,
///   model)` is the active route of this thread they update **both** the
///   route's remembered preference (`RouteSettingsStore`, what the next thread
///   starts from) and this thread's own attachment. Attached threads never
///   re-read the preference, so this does not alter any other thread.
/// - Editing a non-active model updates only the route preference.
pub(crate) async fn edit_model(
    ProviderEnv {
        config,
        agent,
        provider_for_task,
        session,
        resp_tx,
        provider_usage,
    }: ProviderEnv<'_>,
    connection: String,
    model: String,
    effort: Option<String>,
    thinking: Option<bool>,
    overrides: Option<nuo_protocol::CapabilityOverrides>,
) {
    let valid_effort = effort.and_then(|e| {
        let t = e.trim();
        (!t.is_empty())
            .then(|| t.to_ascii_lowercase())
            .filter(|s| nuo_protocol::effort::Effort::parse(s).is_some())
    });
    let parsed_effort = valid_effort
        .as_deref()
        .and_then(nuo_protocol::effort::Effort::parse);

    // Guard the edit against a route that cannot be derived at all (an
    // unknown connection, or a model the surface does not serve). The derived
    // channel itself is not consulted: which knobs apply is the *provider's*
    // declaration, and the request boundary already ignores a knob a route does
    // not expose. This is a validity check, not a knob selector.
    let stores = nuo_model_routing::routing::Stores::load();
    let Some(conn) = stores.connections.get(&connection) else {
        return;
    };
    if let Err(error) = nuo_model_routing::routing::derive_channel(conn, &model, &stores.inputs()) {
        let _ = resp_tx.send(AgentResponse::Error(error.to_string()));
        return;
    }

    let existing_selection = session.provider_selection().await;
    // "The thread's route" has three truthful senses, and an edit to any of them
    // must reach the live provider: the route the thread is *attached* to, the
    // route it would resolve while unattached, and the route the live provider
    // is actually *running* (which can differ from the attachment when the
    // catalog dropped the attached model and the resolver fell back).
    let attached_route = existing_selection
        .as_ref()
        .is_some_and(|sel| sel.is_route(&connection, &model));
    let resolved_connection = existing_selection
        .as_ref()
        .map(|sel| sel.connection.clone())
        .unwrap_or_else(|| config.default_connection.clone());
    let resolved_model = existing_selection
        .as_ref()
        .and_then(|sel| sel.model.clone())
        .filter(|model| !model.is_empty())
        .or_else(|| {
            nuo_model_routing::routing::resolved_model_name_with_usage(
                config,
                &resolved_connection,
                &provider_usage.recency(),
            )
        })
        .unwrap_or_default();
    let resolves_to_route =
        resolved_connection.eq_ignore_ascii_case(&connection) && resolved_model == model;
    let live_is_route = agent
        .provider
        .provider_id()
        .eq_ignore_ascii_case(&connection)
        && agent.provider.model() == model;
    let is_active_for_thread = attached_route || resolves_to_route || live_is_route;

    // the explicit choice **is** the route's remembered preference.
    // This handler is its only writer, and it writes exactly once for both
    // cases below — the difference is whether a live thread also takes the
    // choice now. Capability overrides are route-intrinsic and travel with it.
    let database = &provider_usage.database;
    let preference = match RouteSettingsStore::update(database, |routes| {
        let entry = routes.settings_for_mut(&connection, &model);
        entry.tunings.set_effort(parsed_effort);
        entry.tunings.set_thinking(thinking);
        if let Some(record) = overrides {
            entry.capability_overrides = (!record.is_empty()).then_some(record);
        }
        let preference = entry.tunings.clone();
        // An entry with nothing left is pruned: "cleared" must read as absent,
        // not as an empty opinion.
        if entry.is_empty() {
            routes.remove(&connection, &model);
        }
        preference
    }) {
        Ok(preference) => preference,
        Err(error) => {
            let _ = resp_tx.send(AgentResponse::Error(error));
            return;
        }
    };

    if !is_active_for_thread {
        // Editing a non-active model teaches the route's next thread and leaves
        // every live thread's frozen snapshot alone.
        let _ = resp_tx.send(AgentResponse::ProviderPicker(build_live_picker_state(
            config,
            provider_usage,
        )));
        return;
    }

    // The active route: this thread takes the choice immediately. An attached
    // thread keeps the knobs the request did not carry; an unattached one
    // attaches with the preference this request just produced (read from the
    // in-memory store, so a failed save cannot silently attach a stale value).
    let mut attachment = existing_selection
        .as_ref()
        .filter(|sel| sel.is_route(&connection, &model))
        .cloned()
        .unwrap_or(ProviderSelection {
            connection: connection.clone(),
            model: Some(model.clone()),
            tunings: preference,
        });
    attachment.tunings.set_effort(parsed_effort);
    attachment.tunings.set_thinking(thinking);
    if let Err(error) = session
        .set_provider_selection(Some(attachment.clone()))
        .await
    {
        tracing::warn!(
            ?error,
            "edit_model: could not persist the thread's attachment"
        );
    }

    activate(
        ActivateEnv {
            config,
            agent,
            provider_for_task,
            session: None,
            resp_tx,
            provider_usage,
            attachment: &attachment,
        },
        connection,
        model,
    )
    .await;
}

/// `AgentRequest::ToggleFavorite` — flip the model id in the favorites list.
pub async fn toggle_favorite(
    config: &mut Config,
    resp_tx: &mpsc::UnboundedSender<AgentResponse>,
    provider_usage: &ProviderState,
    id: String,
) {
    if let Some(pos) = config.favorites.iter().position(|fav| *fav == id) {
        config.favorites.remove(pos);
    } else {
        config.favorites.push(id.clone());
    }
    if let Err(error) = config.save_preserving_connection_selection() {
        tracing::warn!(?error, "could not persist favorites");
    }
    let _ = resp_tx.send(AgentResponse::ProviderPicker(build_live_picker_state(
        config,
        provider_usage,
    )));
}

/// `AgentRequest::SetDefaultModel` — make `id` the default AND activate it.
pub async fn set_default_model(
    config: &mut Config,
    agent: &Agent,
    provider_for_task: &Arc<RwLock<Arc<dyn Provider>>>,
    session: &nuo_persistence::thread::ThreadSession,
    resp_tx: &mpsc::UnboundedSender<AgentResponse>,
    provider_usage: &mut ProviderState,
    id: String,
) {
    let stores = nuo_model_routing::routing::Stores::load();
    let entries = nuo_model_routing::routing::derive_entries(&stores.connections, &stores.inputs());
    let current_provider_id = config.default_connection.clone();
    let current_offers = entries
        .iter()
        .find(|e| e.id == current_provider_id)
        .is_some_and(|e| e.offers_model(&id));
    let provider_id = if current_offers {
        current_provider_id
    } else {
        let Some(first_match) = entries.iter().find(|e| e.offers_model(&id)) else {
            tracing::warn!(model = %id, "set_default_model: model is not served by any connection");
            return;
        };
        first_match.id.clone()
    };

    config.default_connection = provider_id.clone();
    config.default_model = Some(id.clone());
    if let Err(error) = config.save() {
        tracing::warn!(?error, "could not persist default model");
    }

    // Attach this thread to the model it is now set to: re-selecting the same
    // route keeps the snapshot it froze, switching models snapshots the new
    // route's remembered preference.
    let attachment = nuo_model_routing::routing::attach(
        session.provider_selection().await.as_ref(),
        &provider_id,
        &id,
    );
    if let Err(error) = session
        .set_provider_selection(Some(attachment.clone()))
        .await
    {
        tracing::warn!(
            ?error,
            "set_default_model: could not persist the route attachment"
        );
    }

    activate(
        ActivateEnv {
            config,
            agent,
            provider_for_task,
            session: None,
            resp_tx,
            provider_usage,
            attachment: &attachment,
        },
        provider_id,
        id,
    )
    .await;
}

pub(crate) fn collect_cached_dynamic_rules(
    cache: &crate::providers::quota_cache::QuotaCache,
) -> std::collections::HashMap<String, Vec<nuo_protocol::ModelAvailabilityRule>> {
    let mut map = std::collections::HashMap::new();

    let stores = nuo_model_routing::routing::Stores::load();
    for conn in &stores.connections.connections {
        if let Some(nuo_protocol::ConnectionUsageState::Available(usage)) = cache.get(&conn.name)
            && !usage.model_rules.is_empty()
        {
            map.insert(conn.name.clone(), usage.model_rules.clone());
            map.entry(conn.provider.clone())
                .or_insert_with(|| usage.model_rules.clone());
        }
    }
    map
}
