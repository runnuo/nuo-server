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
    /// Exact resource URIs. Deny wins, an empty allow list is unrestricted.
    pub allow_resources: Vec<String>,
    pub deny_resources: Vec<String>,
    /// Prompt discovery and retrieval require explicit opt-in.
    pub enable_prompts: bool,
    /// Exact template names, with the same precedence as resource URIs.
    pub allow_prompts: Vec<String>,
    pub deny_prompts: Vec<String>,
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
            .field("enable_prompts", &self.enable_prompts)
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
            allow_resources: Vec::new(),
            deny_resources: Vec::new(),
            enable_prompts: false,
            allow_prompts: Vec::new(),
            deny_prompts: Vec::new(),
            sandbox_root: None,
        }
    }
}

fn permitted(value: &str, allow: &[String], deny: &[String]) -> bool {
    !value.is_empty()
        && value.trim() == value
        && !value.chars().any(char::is_control)
        && !deny.iter().any(|s| s == value)
        && (allow.is_empty() || allow.iter().any(|s| s == value))
}

impl McpServerConfig {
    pub fn admits_tool(&self, name: &str) -> bool {
        permitted(name, &self.allow_tools, &self.deny_tools)
    }

    pub fn admits_resource(&self, uri: &str) -> bool {
        self.enable_resources && permitted(uri, &self.allow_resources, &self.deny_resources)
    }

    pub fn admits_prompt(&self, name: &str) -> bool {
        self.enable_prompts && permitted(name, &self.allow_prompts, &self.deny_prompts)
    }
}

fn default_defer_tools() -> bool {
    true
}

fn default_true() -> bool {
    true
}
