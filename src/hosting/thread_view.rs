//! Snapshotting and lookup helpers for the session-context modal and the
//! session picker. Pure reads — no mutation of agent or session state.
//!
//! Extracted verbatim from `main.rs` to keep the binary entry-point focused on
//! wiring rather than presentation shaping.
use crate::integrations::mcp::{McpRuntime, McpServerState};
use nuo_agent::Agent;
use nuo_persistence::{config::Config, thread::ThreadSession};
use nuo_protocol::{McpServerInfo, ModelInfo, ThreadContextSnapshot, ThreadOverview, ToolInfo};

/// First 8 characters of a session id — short enough for picker rows while
/// still disambiguating in practice.
pub fn short_session_id(id: &str) -> &str {
    id.get(..8).unwrap_or(id)
}

/// Whether each provider has a usable API key (env var or config).
/// Keyless providers (the mock fixture) always report `true`.
///
/// Derived from the provider catalog so the readiness signal and the actual
/// provider construction share one resolution path.
pub fn provider_key_status(_config: &Config) -> Vec<(String, bool)> {
    nuo_model_routing::routing::build_routes()
        .iter()
        .map(|entry| (entry.id.clone(), entry.key_ready()))
        .collect()
}

/// Build a render-ready snapshot of the live session for the session-context
/// modal. Pulls model info from the catalog, tools/permissions/skills from the
/// agent, and MCP server state from the same publication as the tools.
///
/// Sent in reply to [`nuo_protocol::AgentRequest::QueryThreadContext`] and re-sent
/// after any mutation ([`nuo_protocol::AgentRequest::RevokePermission`] /
/// [`nuo_protocol::AgentRequest::ToggleTool`]) so the modal always reflects the
/// post-change state.
pub fn build_session_context(agent: &Agent, mcp_runtime: &McpRuntime) -> ThreadContextSnapshot {
    let provider_id = agent.provider.provider_id();
    let model = agent.provider.model();

    // Catalog entry carries the authoritative display metadata; fall back to
    // the raw model id / empty when the provider isn't a known catalog entry.
    let entry = nuo_model_routing::routing::build_routes()
        .into_iter()
        .find(|e| e.id == provider_id);
    let display_name = entry
        .as_ref()
        .map(|e| e.name.clone())
        .unwrap_or_else(|| model.clone());
    let description = entry
        .as_ref()
        .map(|e| e.description.clone())
        .unwrap_or_default();
    let context_window = entry
        .as_ref()
        .and_then(|e| e.channels.iter().find(|c| c.model == model))
        .map(|c| c.capabilities().context_window)
        .or_else(|| entry.as_ref().map(|e| e.context_window()))
        .unwrap_or(0);
    let api_key_ready = entry.as_ref().map(|e| e.key_ready()).unwrap_or(false);

    let model_info = ModelInfo {
        provider: provider_id,
        capabilities: derive_capabilities(&agent.effective_model_capabilities()),
        image_pause: agent.image_pause_remaining().and_then(|remaining| {
            let retry = std::time::SystemTime::now().checked_add(remaining)?;
            Some(nuo_protocol::ImagePause {
                thread_id: agent.thread_id()?,
                retry_at_ms: retry
                    .duration_since(std::time::UNIX_EPOCH)
                    .ok()?
                    .as_millis()
                    .try_into()
                    .ok()?,
            })
        }),
        display_name,
        model,
        context_window,
        api_key_ready,
        description,
    };

    let (tools, mcp) = mcp_runtime.with_statuses(|statuses| {
        let tools = agent.snapshot_tools();
        let mcp = mcp_servers(statuses, &tools);
        (tools, mcp)
    });
    let permissions = agent.allowed_tools_structured();
    let skills = agent.snapshot_skills();

    ThreadContextSnapshot {
        model: model_info,
        tools,
        permissions,
        skills,
        mcp,
    }
}

/// Tools are already filtered by the live agent's admission policy. Match
/// their publisher, since a sanitized public name can lose punctuation and
/// a configured name can contain the double-underscore separator.
fn mcp_servers(statuses: &[(String, McpServerState)], tools: &[ToolInfo]) -> Vec<McpServerInfo> {
    let mut by_server = std::collections::HashMap::<&str, Vec<String>>::new();
    for tool in tools {
        if let Some(name) = tool.source.strip_prefix("mcp:") {
            by_server.entry(name).or_default().push(tool.name.clone());
        }
    }
    statuses
        .iter()
        .map(|(name, state)| McpServerInfo {
            name: name.clone(),
            state: *state,
            tool_names: by_server.remove(name.as_str()).unwrap_or_default(),
        })
        .collect()
}

/// Heuristic model-capability hints for the Tools / Mcp / Skills / Permissions
/// managers. The live provider exposes the channel-scoped capability view, so
/// a provider's remote catalogue can override a static model baseline.
///
/// Vision is listed only when some layer **declared** it: these
/// hints are read as a statement about the route, and an undeclared route has
/// nothing to state. (The *request* path is permissive instead — an undeclared
/// route still carries images — but that is `accepts_images`, a policy rather
/// than a claim.)
pub fn derive_capabilities(capabilities: &nuo_protocol::ModelCapabilities) -> Vec<String> {
    let mut caps = Vec::new();
    if capabilities.tool_call {
        caps.push("tool calling".to_string());
    }
    if capabilities.reasoning() {
        caps.push("reasoning".to_string());
    }
    if capabilities.vision == Some(true) {
        caps.push("vision".to_string());
    }
    caps
}

/// Render-ready list of past sessions for the picker. Failures (unreadable
/// store, corrupt index) degrade to an empty list rather than surfacing an
/// error: the picker is non-modal and a missing list is recoverable.
pub async fn build_sessions_overview(session: &ThreadSession) -> Vec<ThreadOverview> {
    let mut overview: Vec<ThreadOverview> = match session.list().await {
        Ok(items) => items
            .into_iter()
            .map(|item| ThreadOverview {
                id: item.id,
                title: item.title,
                overview: item.overview,
                created_at: item.created_at,
                updated_at: item.updated_at,
                message_count: item.message_count,
                active: item.active,
                parent_id: item.parent_id,
                origin: item.origin,
                digest: item.digest,
            })
            .collect(),
        Err(_) => Vec::new(),
    };

    if !overview.iter().any(|item| item.active) {
        let summary = session.active_summary().await;
        overview.push(ThreadOverview {
            id: summary.id,
            title: summary.title,
            overview: summary.overview,
            created_at: summary.created_at,
            updated_at: summary.updated_at,
            message_count: summary.message_count,
            active: true,
            parent_id: summary.parent_id,
            origin: summary.origin,
            digest: summary.digest,
        });
        overview.sort_by_key(|item| std::cmp::Reverse(item.updated_at));
    }

    overview
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::integrations::mcp::McpConnectionFailure;

    #[test]
    fn mcp_projection_uses_admitted_tool_sources_and_distinct_connection_states() {
        let tool = |name: &str, source: &str| ToolInfo {
            name: name.into(),
            source: source.into(),
            description: String::new(),
            enabled: false,
            parameters: None,
            risk: None,
            requires_user: false,
            requires_vision: false,
        };
        let servers = mcp_servers(
            &[
                ("desk__v2.example".into(), McpServerState::Connected),
                ("desk".into(), McpServerState::Disabled),
                ("new".into(), McpServerState::Connecting),
                (
                    "slow".into(),
                    McpServerState::Failed(McpConnectionFailure::Timeout),
                ),
            ],
            &[
                tool("mcp__desk__spoof", "builtin"),
                tool(
                    "mcp__desk__v2_example_4da84__lookup",
                    "mcp:desk__v2.example",
                ),
            ],
        );
        assert_eq!(servers[0].state, McpServerState::Connected);
        assert_eq!(
            servers[0].tool_names,
            ["mcp__desk__v2_example_4da84__lookup"]
        );
        assert_eq!(servers[1].state, McpServerState::Disabled);
        assert!(servers[1].tool_names.is_empty());
        assert_eq!(servers[2].state, McpServerState::Connecting);
        assert_eq!(
            servers[3].state,
            McpServerState::Failed(McpConnectionFailure::Timeout)
        );
    }
}
