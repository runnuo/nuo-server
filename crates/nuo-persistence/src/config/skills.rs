//! Skill settings shared by the configuration store and engine loader.
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Skill configuration stored under `[skills]` in `config.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct SkillsConfig {
    /// Additional local directories to scan for skills.
    pub paths: Vec<String>,
    /// Remote skill repositories to fetch and cache.
    pub urls: Vec<String>,
    /// Skill names to disable (case-sensitive).
    pub disabled: Vec<String>,
    /// Project root for `.nuo/skills/` and `.agents/skills/`. Set by the session bootstrap,
    /// never deserialized from `config.toml`.
    /// A session without a project never scans the daemon working directory.
    #[serde(skip)]
    pub project_root: Option<PathBuf>,
    /// Active agent role name (e.g. "philosophist", "developer").
    /// Runtime-populated by the session bootstrap.
    #[serde(skip)]
    pub role: Option<String>,
}

impl SkillsConfig {
    /// True when no skill configuration is present.
    pub fn is_empty(&self) -> bool {
        self.paths.is_empty() && self.urls.is_empty() && self.disabled.is_empty()
    }

    /// True when the given skill name is disabled.
    pub fn is_disabled(&self, name: &str) -> bool {
        self.disabled.iter().any(|n| n == name)
    }
}
