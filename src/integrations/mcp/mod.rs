//! MCP connector — JSON-RPC transport, server lifecycle, tool adapters, live
//! connection state, and periodic catalog refresh.
//!
//! Each session owns its connectors and binds them to its trust store. The
//! engine consumes tools through [`nuo_tool_sdk::DynamicToolSink`]. The wire
//! exposes the client view without exposing local MCP credentials.

mod catalog;
mod client;
mod runtime;

pub use catalog::McpCatalog;
pub use client::{McpNotification, McpNotificationSink, McpServer};
use client::{connect_server, reconnect_server, refresh_server_tools};
pub use runtime::{McpRuntime, ReconfigureReport};
/// Runtime status reported by the MCP connector (owned by `nuo-server`) for each configured server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum McpConnectionStatus {
    Connecting,
    Connected { tools: usize },
    Disabled,
    Failed(String),
}

impl std::fmt::Display for McpConnectionStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Connecting => write!(f, "connecting…"),
            Self::Connected { tools } => write!(f, "connected ({} tools)", tools),
            Self::Disabled => write!(f, "disabled"),
            Self::Failed(error) => write!(f, "failed: {}", error),
        }
    }
}
