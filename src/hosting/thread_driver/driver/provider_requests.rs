use super::*;

impl DriverCtx {
    /// Provider/connection mutation requests, including OAuth task control.
    pub(super) async fn handle_provider(
        &mut self,
        req: AgentRequest,
        config: &mut nuo_persistence::config::Config,
        provider_usage: &mut crate::providers::ProviderState,
    ) {
        let agent = Arc::clone(&self.agent);
        let session = Arc::clone(&self.session);
        let resp_tx = self.resp_tx.clone();
        let provider_for_task = Arc::clone(&self.provider_for_task);
        match req {
            AgentRequest::SwitchConnection {
                provider,
                model,
                api_key,
                base_url,
            } => {
                crate::handlers::handlers_provider::switch(
                    crate::handlers::handlers_provider::ProviderEnv {
                        config,
                        agent: &agent,
                        provider_for_task: &provider_for_task,
                        session: &session,
                        resp_tx: &resp_tx,
                        provider_usage,
                    },
                    provider,
                    model,
                    api_key,
                    base_url,
                )
                .await;
            }
            AgentRequest::RegisterProvider {
                id,
                label,
                root_url,
                protocol,
                user_agent,
                headers,
                catalog_format,
                dialect,
            } => {
                if let Err(e) = crate::handlers::handlers_provider::register_provider(
                    crate::handlers::handlers_provider::RegisterProviderParams {
                        id,
                        label,
                        root_url,
                        protocol,
                        user_agent,
                        headers,
                        catalog_format,
                        dialect,
                    },
                ) {
                    let _ = resp_tx.send(AgentResponse::Error(format!(
                        "Could not register provider: {e}"
                    )));
                }
            }
            AgentRequest::AddConnection {
                name,
                provider,
                api_key,
                models,
                auth,
                headers,
                budget,
                entitlement,
            } => {
                let pending_authorization = self.pending_oauth_authorization.take();
                crate::handlers::handlers_provider::add(
                    crate::handlers::handlers_provider::ProviderEnv {
                        config,
                        agent: &agent,
                        provider_for_task: &provider_for_task,
                        session: &session,
                        resp_tx: &resp_tx,
                        provider_usage,
                    },
                    crate::handlers::handlers_provider::AddConnectionParams {
                        name,
                        provider,
                        api_key,
                        models,
                        auth,
                        headers,
                        budget,
                        entitlement,
                    },
                    pending_authorization,
                )
                .await;
            }
            AgentRequest::ConnectConnection { name, method } => {
                if let Some(task) = self.active_oauth_task.take() {
                    task.abort();
                }
                let resp_tx_clone = resp_tx.clone();
                let connection = name.clone();
                self.active_oauth_task = Some(tokio::spawn(async move {
                    let success = crate::handlers::handlers_provider::run_oauth_for_connect(
                        &resp_tx_clone,
                        connection.clone(),
                        method,
                    )
                    .await;
                    OAuthResult::Connect {
                        provider_id: connection,
                        success,
                    }
                }));
            }
            AgentRequest::RenameConnection { from, to } => {
                crate::handlers::handlers_provider::rename(
                    crate::handlers::handlers_provider::ProviderEnv {
                        config,
                        agent: &agent,
                        provider_for_task: &provider_for_task,
                        session: &session,
                        resp_tx: &resp_tx,
                        provider_usage,
                    },
                    from,
                    to,
                )
                .await;
            }
            AgentRequest::AuthorizeOAuth { method, auth } => {
                if let Some(task) = self.active_oauth_task.take() {
                    task.abort();
                }
                self.pending_oauth_authorization = None;
                let resp_tx_clone = resp_tx.clone();
                let provider = auth.negotiated_provider().unwrap_or("oauth").to_string();
                self.active_oauth_task = Some(tokio::spawn(async move {
                    let tokens = crate::handlers::handlers_provider::authorize(
                        &resp_tx_clone,
                        method,
                        auth.clone(),
                    )
                    .await;
                    OAuthResult::Authorize {
                        auth,
                        provider,
                        tokens,
                    }
                }));
            }
            AgentRequest::CancelAuthorizeOAuth => {
                if let Some(task) = self.active_oauth_task.take() {
                    task.abort();
                }
                self.pending_oauth_authorization = None;
                let _ = resp_tx.send(AgentResponse::ConnectStatus(
                    nuo_protocol::ConnectStatus::Failed {
                        provider: "oauth".to_string(),
                        message: "cancelled".to_string(),
                    },
                ));
            }
            AgentRequest::EditConnection {
                name,
                provider,
                api_key,
                headers,
                budget,
                entitlement,
            } => {
                crate::handlers::handlers_provider::edit(
                    crate::handlers::handlers_provider::ProviderEnv {
                        config,
                        agent: &agent,
                        provider_for_task: &provider_for_task,
                        session: &session,
                        resp_tx: &resp_tx,
                        provider_usage,
                    },
                    name,
                    provider,
                    api_key,
                    headers,
                    Some(budget),
                    entitlement,
                )
                .await;
            }
            AgentRequest::IncludeModel { scope, model } => {
                crate::handlers::handlers_provider::include_model(
                    config,
                    &resp_tx,
                    provider_usage,
                    scope,
                    model,
                )
                .await;
            }
            AgentRequest::ExcludeModel { scope, model_id } => {
                crate::handlers::handlers_provider::exclude_model(
                    config,
                    &resp_tx,
                    provider_usage,
                    scope,
                    model_id,
                )
                .await;
            }
            AgentRequest::ClearModelRule { scope, model_id } => {
                crate::handlers::handlers_provider::clear_model_rule(
                    config,
                    &resp_tx,
                    provider_usage,
                    scope,
                    model_id,
                )
                .await;
            }
            AgentRequest::SetModelCapabilities {
                scope,
                model_id,
                overrides,
            } => {
                crate::handlers::handlers_provider::set_model_capabilities(
                    config,
                    &resp_tx,
                    provider_usage,
                    scope,
                    model_id,
                    overrides,
                )
                .await;
            }
            AgentRequest::EditConnectionModel {
                connection,
                model,
                effort,
                thinking,
                overrides,
            } => {
                crate::handlers::handlers_provider::edit_model(
                    crate::handlers::handlers_provider::ProviderEnv {
                        config,
                        agent: &agent,
                        provider_for_task: &provider_for_task,
                        session: &session,
                        resp_tx: &resp_tx,
                        provider_usage,
                    },
                    connection,
                    model,
                    effort,
                    thinking,
                    overrides,
                )
                .await;
            }
            AgentRequest::DeleteConnection { name } => {
                crate::handlers::handlers_provider::delete(
                    crate::handlers::handlers_provider::ProviderEnv {
                        config,
                        agent: &agent,
                        provider_for_task: &provider_for_task,
                        session: &session,
                        resp_tx: &resp_tx,
                        provider_usage,
                    },
                    name,
                )
                .await;
            }
            AgentRequest::ToggleFavorite { id } => {
                crate::handlers::handlers_provider::toggle_favorite(
                    config,
                    &resp_tx,
                    provider_usage,
                    id,
                )
                .await;
            }
            AgentRequest::SetDefaultModel { id } => {
                crate::handlers::handlers_provider::set_default_model(
                    config,
                    &agent,
                    &provider_for_task,
                    &session,
                    &resp_tx,
                    provider_usage,
                    id,
                )
                .await;
            }
            other => unreachable!("provider request routed to wrong handler: {other:?}"),
        }
    }

    /// Provider/connection read-only queries and background catalog refresh.
    pub(super) async fn handle_provider_query(
        &mut self,
        req: AgentRequest,
        state: crate::providers::ProviderState,
    ) {
        let session = Arc::clone(&self.session);
        let resp_tx = self.resp_tx.clone();
        match req {
            AgentRequest::RefreshProviderModels => {
                // A user refresh always supersedes an in-flight one.
                if let Some(task) = self.active_catalog_sync_task.take() {
                    task.abort();
                }
                let session_id = Some(session.id().await);
                let sink = self.catalog_sync_tx.clone();
                self.active_catalog_sync_task = Some(tokio::spawn(async move {
                    let outcome =
                        nuo_model_routing::routing::sync_remote_routes_streaming(sink).await;
                    CatalogSyncTaskResult {
                        outcome,
                        session_id,
                    }
                }));
                let quota_resp_tx = resp_tx.clone();
                tokio::spawn(async move {
                    crate::handlers::handlers_provider::query_provider_quotas(
                        &state,
                        &quota_resp_tx,
                        None,
                        true,
                    )
                    .await;
                });
            }
            AgentRequest::QueryConnectionDetail { id, force_refresh } => {
                let resp_tx = resp_tx.clone();
                tokio::spawn(async move {
                    crate::handlers::handlers_provider::query_connection_detail(
                        &state,
                        &resp_tx,
                        id,
                        force_refresh,
                    )
                    .await;
                });
            }
            AgentRequest::QueryAllConnectionsUsage { force_refresh } => {
                let resp_tx = resp_tx.clone();
                tokio::spawn(async move {
                    crate::handlers::handlers_provider::query_all_connections_usage(
                        &state,
                        &resp_tx,
                        force_refresh,
                    )
                    .await;
                });
            }
            AgentRequest::QueryProviderQuotas {
                provider,
                force_refresh,
            } => {
                let resp_tx = resp_tx.clone();
                tokio::spawn(async move {
                    crate::handlers::handlers_provider::query_provider_quotas(
                        &state,
                        &resp_tx,
                        provider,
                        force_refresh,
                    )
                    .await;
                });
            }
            other => unreachable!("provider query routed to wrong handler: {other:?}"),
        }
    }
}
