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
pub use nuo_protocol::{McpConnectionFailure, McpServerState};
pub use runtime::{McpRuntime, ReconfigureReport};
