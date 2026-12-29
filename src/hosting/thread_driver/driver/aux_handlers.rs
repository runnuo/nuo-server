//! Auxiliary request-family handlers for [`DriverCtx`] (capabilities, input history,
//! server plugin configuration, and server endpoint inspection).

use nuo_protocol::{AgentRequest, AgentResponse};

use super::DriverCtx;

impl DriverCtx {
    /// Every capability mutation settles with the same authoritative view,
    /// including rejected changes and requests that were already satisfied.
    pub(super) async fn handle_capabilities(&mut self, req: AgentRequest) {
        let result = match req {
            AgentRequest::QueryThreadContext => Ok(()),
            AgentRequest::ToggleSkill { name, enabled } => {
                self.skills_registry.set_session_enabled(&name, enabled)
            }
            AgentRequest::ToggleMcpServer { name, enabled } => {
                self.mcp_runtime.set_enabled(&name, enabled).await
            }
            AgentRequest::ReconnectMcpServer { name } => self.mcp_runtime.reconnect(&name).await,
            AgentRequest::ToggleTool { name, enabled } => self
                .agent
                .set_tool_enabled(&name, enabled)
                .then_some(())
                .ok_or_else(|| {
                    format!(
                        "Tool '{name}' is unknown or already {}.",
                        if enabled { "enabled" } else { "disabled" }
                    )
                }),
            AgentRequest::RevokePermission { tool, scope } => self
                .agent
                .revoke_allowed_tool(&tool, &scope)
                .then_some(())
                .ok_or_else(|| format!("No cached always-allow rule for {tool} {scope}.")),
            AgentRequest::ClearAllPermissions => {
                self.agent.clear_allowed_tools();
                Ok(())
            }
            other => unreachable!("capability request routed to wrong handler: {other:?}"),
        };
        if let Err(message) = result {
            let _ = self.resp_tx.send(AgentResponse::Error(message));
        }
        let snapshot =
            crate::hosting::thread_view::build_session_context(&self.agent, &self.mcp_runtime);
        let _ = self.resp_tx.send(AgentResponse::ThreadContext(snapshot));
    }

    /// Input history and history search.
    pub(super) async fn handle_history(&mut self, req: AgentRequest) {
        let resp_tx = self.resp_tx.clone();
        match req {
            AgentRequest::QueryInputHistory => {
                crate::handlers::handlers_history::query_input_history(
                    self.session.persistence().clone(),
                    &resp_tx,
                )
                .await;
            }
            AgentRequest::RecordInputHistory { entries, dedup } => {
                crate::handlers::handlers_history::record_input_history(
                    self.session.persistence().clone(),
                    entries,
                    dedup,
                )
                .await;
            }
            AgentRequest::DeleteInputHistoryEntry {
                text,
                created_at_ms,
            } => {
                crate::handlers::handlers_history::delete_input_history_entry(
                    self.session.persistence().clone(),
                    text,
                    created_at_ms,
                )
                .await;
            }
            AgentRequest::QueryRouteSettings { provider_id, model } => {
                crate::handlers::handlers_history::query_route_settings(
                    self.session.persistence(),
                    &provider_id,
                    &model,
                    &resp_tx,
                );
            }
            AgentRequest::SearchHistory {
                query,
                workspace,
                limit,
            } => {
                crate::handlers::handlers_history::search_history(
                    self.session.persistence().clone(),
                    &query,
                    workspace.as_deref(),
                    limit,
                    &resp_tx,
                )
                .await;
            }
            other => unreachable!("history request routed to wrong handler: {other:?}"),
        }
    }

    /// Server plugin configuration requests.
    pub(super) async fn handle_plugin_config(
        &mut self,
        req: AgentRequest,
        config: &mut nuo_persistence::config::Config,
    ) {
        let resp_tx = self.resp_tx.clone();
        let plugin_config = self.plugin_config.clone();
        match req {
            AgentRequest::QueryPluginConfig => {
                crate::handlers::handlers_plugin_config::query(&*config, &plugin_config, &resp_tx);
            }
            AgentRequest::UpdatePluginConfig(update) => {
                crate::handlers::handlers_plugin_config::update(
                    config,
                    &plugin_config,
                    *update,
                    &resp_tx,
                )
                .await;
            }
            other => unreachable!("plugin config request routed to wrong handler: {other:?}"),
        }
    }
}
