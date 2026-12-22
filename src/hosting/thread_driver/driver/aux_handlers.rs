//! Auxiliary request-family handlers for [`DriverCtx`] (MCP, input history,
//! web-search/UI settings, and server endpoint inspection).

use std::sync::Arc;

use nuo_protocol::{AgentRequest, AgentResponse};

use super::DriverCtx;

impl DriverCtx {
    /// MCP server toggle/reconnect requests.
    pub(super) async fn handle_mcp(
        &mut self,
        req: AgentRequest,
        config: &nuo_persistence::config::Config,
    ) {
        let agent = Arc::clone(&self.agent);
        let skills_registry = Arc::clone(&self.skills_registry);
        let mcp_runtime = Arc::clone(&self.mcp_runtime);
        let resp_tx = self.resp_tx.clone();
        match req {
            AgentRequest::ToggleMcpServer { name, enabled } => {
                crate::handlers::handlers_thread::toggle_mcp_server(
                    &agent,
                    &skills_registry,
                    &mcp_runtime,
                    config,
                    &resp_tx,
                    name,
                    enabled,
                )
                .await;
            }
            AgentRequest::ReconnectMcpServer { name } => {
                crate::handlers::handlers_thread::reconnect_mcp_server(
                    &agent,
                    &skills_registry,
                    &mcp_runtime,
                    config,
                    &resp_tx,
                    name,
                )
                .await;
            }
            other => unreachable!("MCP request routed to wrong handler: {other:?}"),
        }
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

    /// TUI layout/color and plugin-configuration requests.
    pub(super) async fn handle_plugin_config_ui(
        &mut self,
        req: AgentRequest,
        config: &mut nuo_persistence::config::Config,
    ) {
        let resp_tx = self.resp_tx.clone();
        let plugin_config = self.plugin_config.clone();
        match req {
            AgentRequest::UpdateTuiLayout(layout) => {
                let _ = resp_tx.send(AgentResponse::TuiLayoutUpdated(layout));
            }
            AgentRequest::UpdateTuiColorScheme { name, custom } => {
                let _ = resp_tx.send(AgentResponse::TuiColorSchemeUpdated { name, custom });
            }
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
            other => unreachable!("plugin config/UI request routed to wrong handler: {other:?}"),
        }
    }
}
