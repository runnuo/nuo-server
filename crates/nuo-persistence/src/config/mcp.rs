//! Server MCP declarations and per-server tool filters.
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;

/// One MCP server entry from the `[mcp.<name>]` table of `agent.toml`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct McpServerConfig {
    pub url: Option<String>,
    pub command: Vec<String>,
    pub environment: HashMap<String, String>,
    pub enabled: bool,
    pub read_only: bool,
    pub allow_tools: Vec<String>,
    pub deny_tools: Vec<String>,
    /// Declare this server's tools as deferred (`tool_search` discoverable)
    /// instead of putting every schema in every prompt. Defaults to `true`;
    /// a small server or an embedding without `tool_search` can set false.
    #[serde(default = "default_defer_tools")]
    pub defer_tools: bool,
    /// Expose the server's `resources/list` and `resources/read` endpoints as
    /// discoverable tools alongside its function tools.
    #[serde(default = "default_true")]
    pub enable_resources: bool,
    #[serde(skip)]
    pub sandbox_root: Option<PathBuf>,
}

impl std::fmt::Debug for McpServerConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let env_keys: Vec<&String> = self.environment.keys().collect();
        f.debug_struct("McpServerConfig")
            .field("remote", &self.url.is_some())
            .field("command_length", &self.command.len())
            .field("environment_keys", &env_keys)
            .field("enabled", &self.enabled)
            .field("read_only", &self.read_only)
            .field("allow_tools", &self.allow_tools)
            .field("deny_tools", &self.deny_tools)
            .field("defer_tools", &self.defer_tools)
            .field("enable_resources", &self.enable_resources)
            .field("sandbox_root", &self.sandbox_root)
            .finish()
    }
}

impl Default for McpServerConfig {
    fn default() -> Self {
        Self {
            url: None,
            command: Vec::new(),
            environment: HashMap::new(),
            enabled: true,
            read_only: false,
            allow_tools: Vec::new(),
            deny_tools: Vec::new(),
            defer_tools: true,
            enable_resources: true,
            sandbox_root: None,
        }
    }
}

fn default_defer_tools() -> bool {
    true
}

fn default_true() -> bool {
    true
}
