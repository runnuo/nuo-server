//! User configuration schema and persistence.
use nuo_host::fsutil;
use nuo_host::paths;
mod schedules;
pub use schedules::{
    Agenda, AppPlan, AppRoute, AppRouting, Evolution, Exploration, Goal, Governance, Milestone,
    Notify, Patrol, Planning, Schedule, ScheduleSettings, Scout, Strategy, Team, Tracking, Watch,
    WatchSource, valid_provider_endpoint,
};
mod skills;
pub use skills::SkillsConfig;
mod mcp;
pub use mcp::McpServerConfig;

pub use nuo_protocol::ConnectionAuth as ConfigChannelAuth;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;

pub mod catalog;
pub mod credentials;
pub mod routes;
pub mod types;

pub use catalog::*;
pub use credentials::*;
pub use routes::*;
pub use types::*;

/// Host grants. An absent spawn list selects the public builtins. An explicit
/// list replaces that set, including the empty list which disables creation.
#[derive(Debug, Default, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct CollaborationConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spawn: Option<Vec<String>>,
    /// Exact installed agent/package/tool grants. No implicit custom tools.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub delegated_tools: Vec<nuo_protocol::spawn::DelegatedToolGrant>,
    /// Workflow revisions (64-char lowercase SHA-256 digest or unambiguous
    /// installed workflow ID) granted to interactive sessions via `run_workflow`.
    /// Empty by default; no workflow tool is exposed unless explicitly granted.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub workflows: Vec<String>,
    /// Mutual peers named by hosted session ID.
    pub groups: Vec<Vec<String>>,
    /// One-way requests from the first session ID to the second.
    pub links: Vec<[String; 2]>,
}

impl CollaborationConfig {
    /// True if `value` is a valid 64-character lowercase SHA-256 workflow digest
    /// or a valid logical workflow identifier (`Schedule::valid_topic`).
    pub fn valid_workflow_grant(value: &str) -> bool {
        let is_digest = value.len() == 64
            && value
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase());
        is_digest || Schedule::valid_topic(value)
    }
}

#[derive(Debug, Serialize, Clone)]
pub struct Config {
    pub schedules: Vec<Schedule>,
    pub collaboration: CollaborationConfig,
    pub default_connection: String,
    pub mcp: HashMap<String, McpServerConfig>,
    /// Maximum number of attempts for a single model request when the connection returns a
    /// transient error (HTTP 408/429/5xx, connection, timeout). The initial try
    /// counts as the first attempt, so this is the *total* attempts, not extra
    /// retries. Clamped to `[1, 60]` at the call site.
    pub connection_retry_max_attempts: usize,
    /// Maximum number of **stream restarts** after a model turn has already
    /// produced visible output (assistant text, reasoning, or a tool-call
    /// announcement). A mid-stream failure is not the same fault as a request
    /// that never produced output: the attempt's visible state must be
    /// discarded and the provider is usually going to fail the same way again,
    /// so this budget is deliberately small. `0` allows no restart at all.
    /// Clamped to `[0, 10]` at the call site.
    pub connection_stream_restart_max_attempts: usize,
    /// Base delay (ms) for truncated exponential backoff between retries:
    /// `base_ms * 2^(attempt - 1)` with equal jitter, capped by `connection_retry_max_ms`.
    pub connection_retry_base_ms: u64,
    /// Hard cap (ms) on client-side exponential backoff delay. Server-supplied
    /// `Retry-After` headers are honored up to the provider profile's ceiling
    /// rather than being truncated to this cap.
    pub connection_retry_max_ms: u64,
    /// The model id to use within the active connection. For single-model
    /// connections this mirrors the connection's pinned model; for multi-model
    /// connections (opencode-go) it selects which of the connection's models is
    /// active. `None` falls back to the connection's default model.
    #[serde(default)]
    pub default_model: Option<String>,
    /// Favorite model ids for quick access in the Models picker (
    /// moved favorite from provider-level to per-model). Stored as a flat list
    /// of model wire ids; a starred daily-driver model sorts to the top of the
    /// flat list wherever it is served.
    #[serde(default)]
    pub favorites: Vec<String>,
    /// Model ids or glob patterns (e.g. `"gemini-3.6-flash*"`) to hide from
    /// model pickers across all connections.
    #[serde(default)]
    pub hidden_models: Vec<String>,
    /// Skill configuration (`[skills]` table).
    #[serde(default)]
    pub skills: SkillsConfig,
    /// Declarative permission rules (`[permissions]` table). Each entry is a
    /// `[[permissions.allow]]` rule (`tool` + `scope`) pre-seeded into the
    /// allowlist at startup, so default policies are data-driven rather than
    /// only interactive. Runtime "Always" decisions persist to `permission_rules`
    /// in `nuo.db`; these config rules are re-applied on every start.
    #[serde(default)]
    pub permissions: PermissionConfig,
    /// Filesystem roots admitted in addition to the active project root.
    /// This is user-owned global policy and is independent of project asset
    /// trust.
    #[serde(default)]
    pub workspace: WorkspaceConfig,
    /// Bash command safety policy (`[bash_policy]` table). Built-in dangerous
    /// command rules are compiled into the agent; this config supplies only
    /// user overrides/additional rules and guard toggles.
    #[serde(default)]
    pub bash_policy: BashPolicyConfig,
    /// Per-plugin behavior (`[plugins.<id>]`). Each plugin owns its own
    /// schema; this layer stores whatever keys a plugin declared, flat
    /// (`"search.provider" = "exa"`), so no platform code names a field.
    /// Secrets never live here — they belong to `credentials.toml`.
    #[serde(default)]
    pub plugins: PluginConfigValues,
    /// Top-level agent behaviour (`[agent]` table):
    /// opt-in hard-stop budget and the doom-loop guard toggle. See [`AgentConfig`]
    /// for the per-field semantics and TOML examples.
    #[serde(default)]
    pub agent: AgentConfig,
    pub execution: nuo_protocol::ExecutionLimits,
    /// Lifecycle event hooks (`[[hooks]]` array). Each entry fires a
    /// shell command at one lifecycle point; see [`HookSpec`].
    #[serde(default)]
    pub hooks: Vec<HookSpec>,
    /// Per-model tool-variant selection (`[tool_variants."<model-id>"]`
    /// table). When talking to the named model, each listed capability is
    /// realized by the named variant instead of its default. See
    /// [`ToolVariantsConfig`].
    #[serde(default)]
    pub tool_variants: ToolVariantsConfig,
    /// User-authored scoped instructions (`[[instructions.user]]`).
    /// The user source of the unified instruction pipeline.
    #[serde(default)]
    pub instructions: UserInstructionsConfig,
    /// Server lifecycle knobs: the `[server]` (or legacy `[server]`) table of
    /// `config.toml`. Controls how the session server exits — its shutdown
    /// grace budget and its idle-empty auto-exit.
    pub server: ServerConfig,
    /// The declared answer language (`response_language` in `agent.toml`,
    /// ). `None` declares nothing, so no language block is rendered.
    ///
    /// This is a *validated* type, not a string: it is rendered into the system
    /// prompt, so a multi-line or envelope-breaking value is refused at the
    /// config boundary instead of authoring instructions
    /// ([`nuo_protocol::ResponseLanguage`]).
    pub response_language: Option<nuo_protocol::ResponseLanguage>,
    /// Preserve the external memory subsystem's configuration on unrelated edits.
    pub memory: Option<toml::Table>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            default_connection: String::new(),
            schedules: vec![],
            collaboration: CollaborationConfig::default(),
            mcp: HashMap::new(),
            connection_retry_max_attempts: 8,
            connection_stream_restart_max_attempts: 3,
            connection_retry_base_ms: 1_000,
            connection_retry_max_ms: 30_000,
            default_model: None,
            favorites: Vec::new(),
            hidden_models: Vec::new(),
            skills: SkillsConfig::default(),
            permissions: PermissionConfig::default(),
            workspace: WorkspaceConfig::default(),
            bash_policy: BashPolicyConfig::default(),
            plugins: PluginConfigValues::new(),
            agent: AgentConfig::default(),
            execution: nuo_protocol::ExecutionLimits::default(),
            hooks: Vec::new(),
            tool_variants: ToolVariantsConfig::default(),
            instructions: UserInstructionsConfig::default(),
            server: ServerConfig::default(),
            response_language: None,
            memory: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
struct DomainServerFile {
    #[serde(
        default,
        deserialize_with = "schedules::parse",
        skip_serializing_if = "Vec::is_empty"
    )]
    schedules: Vec<Schedule>,
    #[serde(skip_serializing_if = "Option::is_none")]
    collaboration: Option<CollaborationConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    lifecycle: Option<DomainServerLifecycle>,
    #[serde(skip_serializing_if = "Option::is_none")]
    network: Option<DomainServerNetwork>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
struct DomainServerLifecycle {
    #[serde(skip_serializing_if = "Option::is_none")]
    shutdown_grace_secs: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    idle_exit_minutes: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
struct DomainServerNetwork {
    #[serde(skip_serializing_if = "Option::is_none")]
    local_auth: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
struct DomainClientFile {
    #[serde(skip_serializing_if = "Option::is_none")]
    connection: Option<DomainClientConnection>,
    #[serde(skip_serializing_if = "Option::is_none")]
    resilience: Option<DomainClientResilience>,
    #[serde(skip_serializing_if = "Option::is_none")]
    models: Option<DomainClientModels>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
struct DomainClientConnection {
    #[serde(skip_serializing_if = "Option::is_none")]
    default_connection: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    default_model: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
struct DomainClientResilience {
    #[serde(skip_serializing_if = "Option::is_none")]
    retry_max_attempts: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stream_restart_max_attempts: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    retry_base_delay_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    retry_max_delay_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
struct DomainClientModels {
    #[serde(skip_serializing_if = "Option::is_none")]
    favorites: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    hidden: Option<Vec<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
struct DomainAgentFile {
    #[serde(skip_serializing_if = "Option::is_none")]
    memory: Option<toml::Table>,
    #[serde(skip_serializing_if = "Option::is_none")]
    agent: Option<AgentConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    execution: Option<nuo_protocol::ExecutionLimits>,
    /// Retired key: context thresholds always follow the active model's
    /// window and are not user-tunable. Accepted (and ignored) so files written
    /// by older builds still load; never written back.
    #[serde(skip_serializing)]
    context: Option<toml::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    permissions: Option<PermissionConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    workspace: Option<WorkspaceConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    bash_policy: Option<BashPolicyConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    plugins: Option<PluginConfigValues>,
    #[serde(skip_serializing_if = "Option::is_none")]
    skills: Option<SkillsConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    mcp: Option<HashMap<String, McpServerConfig>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    hooks: Option<Vec<HookSpec>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_variants: Option<ToolVariantsConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    instructions: Option<UserInstructionsConfig>,
    /// The declared answer language. Validated on load: a value that could
    /// author prompt syntax is a fatal config error, not a coerced tag.
    #[serde(skip_serializing_if = "Option::is_none")]
    response_language: Option<String>,
}

/// Fail-fast boundary for the configuration matrix (`[INV-CONF-04]`).
///
/// A malformed or unmigratable config file is unrecoverable: carrying on would run
/// the daemon on a half-applied domain matrix, which is precisely the silent
/// degradation that invariant forbids. Kept as *one* auditable abort point rather
/// than scattered `panic!`s, and exempted from the workspace `panic` deny because
/// no caller can act on the error — `Config::load` is deliberately infallible.
#[allow(clippy::panic)]
fn fatal_config(message: std::fmt::Arguments<'_>) -> ! {
    panic!("nuo: {message}");
}

impl Config {
    pub fn load() -> Self {
        let mut cfg = Config::default();
        Self::apply_domain_overlays(&mut cfg);
        cfg
    }

    /// Strictly validate one domain file's source against its schema. Used by
    /// `nuo config check`; unknown keys, type errors, and shape errors inside a
    /// validated value (the answer language's tag) are reported.
    ///
    /// The two checks are deliberately separate: serde proves the *document*
    /// shape, and `ResponseLanguage::parse` proves the one field whose value is
    /// rendered into the prompt. A `nuo config check` that accepted a tag the
    /// loader would later refuse would be a check that does not check.
    pub(crate) fn validate_domain_source(label: &str, content: &str) -> Result<(), String> {
        match label {
            "server.toml" => toml::from_str::<DomainServerFile>(content)
                .map(|_| ())
                .map_err(|e| e.to_string()),
            "client.toml" => toml::from_str::<DomainClientFile>(content)
                .map(|_| ())
                .map_err(|e| e.to_string()),
            "agent.toml" => {
                let doc = toml::from_str::<DomainAgentFile>(content).map_err(|e| e.to_string())?;
                if let Some(language) = doc.response_language {
                    nuo_protocol::ResponseLanguage::parse(&language)
                        .map_err(|error| format!("`response_language`: {error}"))?;
                }
                Ok(())
            }
            other => Err(format!("unknown domain file `{other}`")),
        }
    }

    /// Read one domain file. Absent → `None`; present but malformed → hard
    /// failure (fail-fast, `[INV-CONF-04]`).
    fn load_domain<T: serde::de::DeserializeOwned>(path: &std::path::Path) -> Option<T> {
        let content = match fs::read_to_string(path) {
            Ok(content) => content,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
            Err(error) => fatal_config(format_args!(
                "cannot read config file {}: {error}",
                path.display()
            )),
        };
        match toml::from_str::<T>(&content) {
            Ok(value) => Some(value),
            Err(error) => fatal_config(format_args!(
                "invalid config file {}: {error}",
                path.display()
            )),
        }
    }

    fn apply_domain_overlays(cfg: &mut Config) {
        // 1. server.toml
        if let Some(server) =
            Self::load_domain::<DomainServerFile>(&Self::server_config_file_path())
        {
            cfg.schedules = server.schedules;
            cfg.collaboration = server.collaboration.unwrap_or_default();
            if let Some(lc) = server.lifecycle {
                if let Some(s) = lc.shutdown_grace_secs {
                    cfg.server.shutdown_grace_secs = s;
                }
                if let Some(i) = lc.idle_exit_minutes {
                    cfg.server.idle_exit_minutes = i;
                }
            }
            if let Some(nw) = server.network
                && let Some(la) = nw.local_auth
            {
                cfg.server.local_auth = la;
            }
        }

        // 2. client.toml
        if let Some(client) =
            Self::load_domain::<DomainClientFile>(&Self::client_config_file_path())
        {
            if let Some(conn) = client.connection {
                if let Some(c) = conn.default_connection {
                    cfg.default_connection = c;
                }
                if let Some(m) = conn.default_model {
                    cfg.default_model = Some(m);
                }
            }
            if let Some(res) = client.resilience {
                if let Some(a) = res.retry_max_attempts {
                    cfg.connection_retry_max_attempts = a;
                }
                if let Some(a) = res.stream_restart_max_attempts {
                    cfg.connection_stream_restart_max_attempts = a;
                }
                if let Some(b) = res.retry_base_delay_ms {
                    cfg.connection_retry_base_ms = b;
                }
                if let Some(m) = res.retry_max_delay_ms {
                    cfg.connection_retry_max_ms = m;
                }
            }
            if let Some(models) = client.models {
                if let Some(f) = models.favorites {
                    cfg.favorites = f;
                }
                if let Some(h) = models.hidden {
                    cfg.hidden_models = h;
                }
            }
        }

        // 3. agent.toml
        if let Some(agent_doc) =
            Self::load_domain::<DomainAgentFile>(&Self::agent_config_file_path())
        {
            if let Some(a) = agent_doc.agent {
                cfg.agent = a;
            }
            if let Some(limits) = agent_doc.execution {
                cfg.execution = limits;
            }
            if agent_doc.context.is_some() {
                tracing::warn!(
                    "agent.toml `[context]` is retired and ignored: compaction thresholds \
                     follow the active model's context window; the section is dropped on the \
                     next config save"
                );
            }
            if let Some(p) = agent_doc.permissions {
                cfg.permissions = p;
            }
            if let Some(b) = agent_doc.bash_policy {
                cfg.bash_policy = b;
            }
            if let Some(plugins) = agent_doc.plugins {
                cfg.plugins = plugins;
            }
            if let Some(s) = agent_doc.skills {
                cfg.skills = s;
            }
            if let Some(m) = agent_doc.mcp {
                cfg.mcp = m;
            }
            if let Some(h) = agent_doc.hooks {
                cfg.hooks = h;
            }
            cfg.memory = agent_doc.memory;
            if let Some(tv) = agent_doc.tool_variants {
                cfg.tool_variants = tv;
            }
            if let Some(instructions) = agent_doc.instructions {
                if let Err(error) = instructions.validate() {
                    fatal_config(format_args!("invalid agent.toml instructions: {error}"));
                }
                cfg.instructions = instructions;
            }
            if let Some(language) = agent_doc.response_language {
                match nuo_protocol::ResponseLanguage::parse(&language) {
                    Ok(language) => cfg.response_language = Some(language),
                    Err(error) => fatal_config(format_args!(
                        "invalid agent.toml `response_language`: {error}"
                    )),
                }
            }
            if let Some(ws) = agent_doc.workspace {
                cfg.workspace = ws;
            }
        }
    }

    /// Persist the aggregate into the domain matrix
    /// (`server.toml`, `client.toml`, `agent.toml`). Each file is written from
    /// a serialisable domain document, so the on-disk shape is exactly the
    /// strict schema the loader parses.
    pub fn save_domain_files(&self) -> Result<(), Box<dyn std::error::Error>> {
        let server = DomainServerFile {
            schedules: self.schedules.clone(),
            collaboration: (self.collaboration != CollaborationConfig::default())
                .then(|| self.collaboration.clone()),
            lifecycle: Some(DomainServerLifecycle {
                shutdown_grace_secs: Some(self.server.shutdown_grace_secs),
                idle_exit_minutes: Some(self.server.idle_exit_minutes),
            }),
            network: Some(DomainServerNetwork {
                local_auth: Some(self.server.local_auth),
            }),
        };
        fsutil::atomic_write_bytes(
            &Self::server_config_file_path(),
            toml::to_string_pretty(&server)?.as_bytes(),
        )?;

        let client = DomainClientFile {
            connection: Some(DomainClientConnection {
                default_connection: Some(self.default_connection.clone()),
                default_model: self.default_model.clone(),
            }),
            resilience: Some(DomainClientResilience {
                retry_max_attempts: Some(self.connection_retry_max_attempts),
                stream_restart_max_attempts: Some(self.connection_stream_restart_max_attempts),
                retry_base_delay_ms: Some(self.connection_retry_base_ms),
                retry_max_delay_ms: Some(self.connection_retry_max_ms),
            }),
            models: Some(DomainClientModels {
                favorites: Some(self.favorites.clone()),
                hidden: Some(self.hidden_models.clone()),
            }),
        };
        fsutil::atomic_write_bytes(
            &Self::client_config_file_path(),
            toml::to_string_pretty(&client)?.as_bytes(),
        )?;

        let agent = DomainAgentFile {
            memory: self.memory.clone(),
            agent: Some(self.agent.clone()),
            execution: Some(self.execution),
            context: None,
            permissions: Some(self.permissions.clone()),
            workspace: Some(self.workspace.clone()),
            bash_policy: Some(self.bash_policy.clone()),
            plugins: (!self.plugins.is_empty()).then(|| self.plugins.clone()),
            skills: Some(self.skills.clone()),
            mcp: Some(self.mcp.clone()),
            hooks: Some(self.hooks.clone()),
            tool_variants: Some(self.tool_variants.clone()),
            instructions: if self.instructions.is_empty() {
                None
            } else {
                Some(self.instructions.clone())
            },
            response_language: self
                .response_language
                .as_ref()
                .map(|language| language.as_str().to_string()),
        };
        fsutil::atomic_write_bytes(
            &Self::agent_config_file_path(),
            toml::to_string_pretty(&agent)?.as_bytes(),
        )?;

        Ok(())
    }

    /// Load only the `[mcp.*]` table from a project-local `.nuo/config.toml`
    /// Returns an empty map when the file or table is absent.
    ///
    /// This reads a *narrow* projection — just the mcp table — so unrelated
    /// well-formed keys do not affect the result. Project-scope MCP stays
    /// quarantined until the current MCP-domain digest is trusted; this
    /// function is pure parsing, and the caller applies the decision.
    pub fn load_project_mcp(project_root: &std::path::Path) -> HashMap<String, McpServerConfig> {
        let path = project_root.join(".nuo/config.toml");
        // Deserialize into a struct that only declares `mcp`, ignoring every
        // other key the project file may carry (deny_unknown_fields off).
        #[derive(Deserialize)]
        struct ProjectMcpProjection {
            #[serde(default)]
            mcp: HashMap<String, McpServerConfig>,
        }
        let mut servers = match fs::read_to_string(&path) {
            Ok(content) => match toml::from_str::<ProjectMcpProjection>(&content) {
                Ok(parsed) => parsed.mcp,
                Err(err) => {
                    tracing::warn!(
                        path = %path.display(),
                        error = %err,
                        "project .nuo/config.toml has invalid [mcp.*]; ignoring that MCP source"
                    );
                    HashMap::new()
                }
            },
            Err(_) => HashMap::new(),
        };

        // `.nuo/mcp.json` follows the common MCP client shape while retaining
        // Nuo's `read_only` and `enabled` policy fields. A JSON definition with
        // the same name replaces the TOML entry, giving the dedicated file a
        // deterministic precedence.
        #[derive(Deserialize, Default)]
        struct ProjectMcpJson {
            #[serde(default, rename = "mcpServers")]
            mcp_servers: HashMap<String, ProjectMcpJsonServer>,
        }
        #[derive(Deserialize)]
        struct ProjectMcpJsonServer {
            #[serde(default)]
            url: Option<String>,
            #[serde(default)]
            command: Option<String>,
            #[serde(default)]
            args: Vec<String>,
            #[serde(default, rename = "env")]
            environment: HashMap<String, String>,
            #[serde(default = "default_true")]
            enabled: bool,
            #[serde(default)]
            read_only: bool,
            /// Config-time tool scoping (follow-up): original-name
            /// allow/deny lists, same semantics as `[mcp.<name>]` TOML.
            #[serde(default)]
            allow_tools: Vec<String>,
            #[serde(default)]
            deny_tools: Vec<String>,
            #[serde(default = "default_true")]
            defer_tools: bool,
            #[serde(default = "default_true")]
            enable_resources: bool,
            #[serde(default)]
            allow_resources: Vec<String>,
            #[serde(default)]
            deny_resources: Vec<String>,
            #[serde(default)]
            enable_prompts: bool,
            #[serde(default)]
            allow_prompts: Vec<String>,
            #[serde(default)]
            deny_prompts: Vec<String>,
        }
        fn default_true() -> bool {
            true
        }

        let json_path = project_root.join(".nuo/mcp.json");
        if let Ok(content) = fs::read_to_string(&json_path) {
            match serde_json::from_str::<ProjectMcpJson>(&content) {
                Ok(parsed) => {
                    for (name, entry) in parsed.mcp_servers {
                        let url = entry.url.filter(|u| !u.trim().is_empty());
                        let mut command = Vec::new();
                        if let Some(cmd) = entry.command.filter(|c| !c.trim().is_empty()) {
                            command.push(cmd);
                            command.extend(entry.args);
                        }
                        if url.is_none() && command.is_empty() {
                            tracing::warn!(
                                path = %json_path.display(),
                                server = %name,
                                "project .nuo/mcp.json entry has neither `url` nor `command`; skipping"
                            );
                            continue;
                        }
                        servers.insert(
                            name,
                            McpServerConfig {
                                url,
                                command,
                                environment: entry.environment,
                                enabled: entry.enabled,
                                read_only: entry.read_only,
                                allow_tools: entry.allow_tools,
                                deny_tools: entry.deny_tools,
                                defer_tools: entry.defer_tools,
                                enable_resources: entry.enable_resources,
                                allow_resources: entry.allow_resources,
                                deny_resources: entry.deny_resources,
                                enable_prompts: entry.enable_prompts,
                                allow_prompts: entry.allow_prompts,
                                deny_prompts: entry.deny_prompts,
                                sandbox_root: None,
                            },
                        );
                    }
                }
                Err(err) => {
                    tracing::warn!(
                        path = %json_path.display(),
                        error = %err,
                        "project .nuo/mcp.json is invalid; ignoring that MCP source"
                    );
                }
            }
        }

        let root =
            std::fs::canonicalize(project_root).unwrap_or_else(|_| project_root.to_path_buf());
        for config in servers.values_mut() {
            config.sandbox_root = Some(root.clone());
        }
        servers
    }

    /// Merge a project-local MCP server set into this (global-origin) config.
    /// A project entry with the same name as a global entry **replaces** it
    /// wholesale; project entries with new names are added. The
    /// result is the effective `[mcp.*]` set the runtime connects to.
    pub fn merge_project_mcp(&mut self, project_mcp: HashMap<String, McpServerConfig>) {
        for (name, cfg) in project_mcp {
            self.mcp.insert(name, cfg);
        }
    }

    /// Load only the `[[hooks]]` array from a project-local
    /// `.nuo/config.toml`. Returns an empty vec when the file or table is
    /// absent. Like [`Self::load_project_mcp`], this is a *narrow* projection
    /// (just the hooks array) so an unrelated key in the project file does not
    /// fail the whole load. Project-scope hooks are quarantined until their
    /// exact extension content is trusted; the caller applies the gate.
    ///
    /// A project `[[hooks]]` entry whose `command` points at a project-supplied
    /// script (e.g. `.nuo/hooks/lint.sh`) is the same class of hazard as a
    /// project `[mcp.*]` server: a cloned/vendored repo must not gain shell
    /// execution merely because the user opened it.
    pub fn load_project_hooks(project_root: &std::path::Path) -> Vec<HookSpec> {
        let path = project_root.join(".nuo/config.toml");
        let Some(content) = fs::read_to_string(&path).ok() else {
            return Vec::new();
        };
        // Deserialize into a struct that only declares `hooks`, ignoring every
        // other key the project file may carry (deny_unknown_fields off).
        #[derive(Deserialize)]
        struct ProjectHooksProjection {
            #[serde(default)]
            hooks: Vec<HookSpec>,
        }
        match toml::from_str::<ProjectHooksProjection>(&content) {
            Ok(mut parsed) => {
                let root = std::fs::canonicalize(project_root)
                    .unwrap_or_else(|_| project_root.to_path_buf());
                for hook in &mut parsed.hooks {
                    hook.sandbox_root = Some(root.clone());
                }
                parsed.hooks
            }
            Err(err) => {
                tracing::warn!(
                    path = %path.display(),
                    error = %err,
                    "project .nuo/config.toml has invalid [[hooks]]; ignoring project hooks"
                );
                Vec::new()
            }
        }
    }

    /// Load only the `[workspace].additional_roots` array from a project-local
    /// `.nuo/config.toml`. Returns an empty vec when the file or table is
    /// absent. Like [`Self::load_project_mcp`] and [`Self::load_project_hooks`],
    /// this is a narrow projection (just the workspace table). Project-scope
    /// additional roots remain quarantined until the `ex-workspace` domain is trusted.
    pub fn load_project_additional_roots(project_root: &std::path::Path) -> Vec<String> {
        let path = project_root.join(".nuo/config.toml");
        let Some(content) = fs::read_to_string(&path).ok() else {
            return Vec::new();
        };
        #[derive(Deserialize)]
        struct ProjectWorkspaceProjection {
            #[serde(default)]
            workspace: ProjectWorkspaceConfig,
        }
        #[derive(Deserialize, Default)]
        struct ProjectWorkspaceConfig {
            #[serde(default)]
            additional_roots: Vec<String>,
        }
        match toml::from_str::<ProjectWorkspaceProjection>(&content) {
            Ok(parsed) => parsed.workspace.additional_roots,
            Err(err) => {
                tracing::warn!(
                    path = %path.display(),
                    error = %err,
                    "project .nuo/config.toml has invalid [workspace]; ignoring project additional_roots"
                );
                Vec::new()
            }
        }
    }

    /// Append project-local `[[hooks]]` to this config's (global-origin) hooks.
    /// Project hooks are appended *after* global ones so the global ordering is
    /// preserved; hook semantics within one event are order-independent (each
    /// hook decides independently), so concatenation is sufficient.
    pub fn merge_project_hooks(&mut self, project_hooks: Vec<HookSpec>) {
        self.hooks.extend(project_hooks);
    }

    /// Persist the declared answer language on its own (`/language`).
    ///
    /// Deliberately **not** [`Config::save`] and deliberately not a field copy of
    /// the whole snapshot: this key is the one prompt-visible setting a user
    /// changes mid-session, and routing it through the general save would (a)
    /// resurrect every other user-owned table from a possibly stale snapshot and
    /// (b) make an explicitly runtime-owned setting look like a selection flush.
    ///
    /// The write is load → set one key → save under the same file lock the
    /// general path takes, so a concurrent `/models` or a hand edit lands either
    /// before or after it, never inside it. `None` removes the key, which is the
    /// same state as never declaring one.
    ///
    /// `self` is updated in place on success, so the caller's live snapshot — the
    /// one `/models` re-seeds the agent from — cannot disagree with the file. The
    /// other tables in `self` are deliberately left alone: they may hold
    /// project-level merges that never belong in the user-owned file.
    pub fn persist_response_language(
        &mut self,
        language: Option<&nuo_protocol::ResponseLanguage>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let lock_anchor = Self::client_config_file_path();
        let _lock = fsutil::FileLock::acquire(&lock_anchor)
            .map_err(|e| format!("could not lock config file: {e}"))?;
        let mut out = Config::default();
        Self::apply_domain_overlays(&mut out);
        out.response_language = language.cloned();
        out.save_domain_files()?;
        self.response_language = language.cloned();
        Ok(())
    }

    pub fn save(&self) -> Result<(), Box<dyn std::error::Error>> {
        Self::save_inner(self, false)
    }

    /// Persist one plugin's table (`[plugins.<id>]`) without clobbering a
    /// concurrent hand-edit of anything else.
    ///
    /// Follows the same ownership-based reconciliation as
    /// [`Self::save_preserving_connection_selection`]: every other table is
    /// taken verbatim from disk, and only the plugin table this call is
    /// mutating comes from `self` (absent → removed). The reconciled document
    /// is folded back into `self`, so the in-memory copy reflects what was
    /// actually written.
    pub fn save_plugin_table(&mut self, plugin_id: &str) -> Result<(), Box<dyn std::error::Error>> {
        let lock_anchor = Self::client_config_file_path();
        let _lock = fsutil::FileLock::acquire(&lock_anchor)
            .map_err(|e| format!("could not lock config file: {e}"))?;
        let mut out = Config::default();
        Self::apply_domain_overlays(&mut out);
        match self.plugins.get(plugin_id) {
            Some(values) => {
                out.plugins.insert(plugin_id.to_string(), values.clone());
            }
            None => {
                out.plugins.remove(plugin_id);
            }
        }
        out.save_domain_files()?;
        self.plugins = out.plugins;
        Ok(())
    }

    /// Persist config while leaving the on-disk `default_provider` /
    /// `default_model` selection untouched. Used by mutations that are not
    /// selection changes (favorites, provider metadata edits, TUI
    /// preferences) so they never leak the in-memory selection — which may
    /// carry a resumed session's provider pin — into `config.toml`. The
    /// `/models` switch itself calls [`Config::save`]: updating the global
    /// Persist config while leaving the on-disk `default_connection` /
    /// `default_model` selection untouched.
    pub fn save_preserving_connection_selection(&self) -> Result<(), Box<dyn std::error::Error>> {
        Self::save_inner(self, true)
    }

    /// Merge-save: flush this snapshot to `config.toml` without clobbering a
    /// concurrent user hand-edit.
    ///
    /// The in-memory `Config` is loaded once at process start and
    /// lives on for the server's whole lifetime, while the file can change
    /// under it at any moment. A naive whole-file rewrite therefore resurrects
    /// anything the user deleted — the reported bug: removing
    /// `[workspace].additional_roots` from `~/.config/nuo-server/agent.toml` while a
    /// session was open, then doing anything that saves (a `/models` switch, a
    /// favorite toggle), put the deleted entries straight back.
    ///
    /// The fix is **ownership-based reconciliation**: only the fields a save
    /// call actually *means* to write come from `self`; everything else comes
    /// from the on-disk document read under the lock.
    ///
    /// * **Runtime-owned** — the selection pair. `Config::save` (deliberate
    ///   selection change) writes `self`'s values; `save_preserving…` keeps
    ///   the disk's, falling back to `self` only when the disk default is
    ///   empty/never set. The runtime is the authority for the value it just
    ///   changed, and each such change is an explicit user action.
    /// * **User-owned** — every other field (workspace, favorites,
    ///   `[plugins.*]`, agent, mcp, hooks, …) is taken verbatim from disk. The disk was
    ///   potentially edited *after* the snapshot was taken, so it is the
    ///   newer truth; a stale snapshot must never overwrite it. Runtime
    ///   mutations of user-owned tables (web settings, favorites, `nuo mcp
    ///   add`) follow load → mutate → save, so their in-memory copy already
    ///   matches disk and this rule is a no-op for them — with one bounded
    ///   exception: a runtime mutation racing a same-table hand edit in the
    ///   millisecond window loses the runtime mutation. That is the honest
    ///   resolution of an inherently ambiguous race; a silent clobber of the
    ///   user's edit is strictly worse.
    ///
    /// The reconciled document is written out but **not** folded back into
    /// `self`: a save is a pure flush, so a handler holding `&mut Config`
    /// never silently absorbs a user edit mid-request.
    ///
    /// Note on `[workspace].additional_roots` specifically: the runtime's
    /// project-trust merge is applied to
    /// local clones and resolution views only — the persisted file has always
    /// meant *user-declared* global roots. Reconciling that array from disk
    /// (instead of unioning the snapshot) therefore preserves the intended
    /// semantics exactly, and makes the user's deletion permanent.
    fn save_inner(
        &self,
        preserve_connection_selection: bool,
    ) -> Result<(), Box<dyn std::error::Error>> {
        // Serialise against other `nuo` instances ( pattern). The lock
        // is anchored on the client file (which owns the selection pair).
        let lock_anchor = Self::client_config_file_path();
        let _lock = fsutil::FileLock::acquire(&lock_anchor)
            .map_err(|e| format!("could not lock config file: {e}"))?;

        // Ownership-based reconciliation: the user-owned domain
        // tables come from the on-disk domain files *as they are right now*, so
        // a stale snapshot can never resurrect a hand-deleted entry. Only the
        // runtime-owned selection pair is taken from `self`, and only when this
        // is a deliberate selection change.
        let mut out = Config::default();
        Self::apply_domain_overlays(&mut out);
        if preserve_connection_selection {
            if out.default_connection.is_empty() {
                out.default_connection = self.default_connection.clone();
            }
        } else {
            out.default_connection = self.default_connection.clone();
            out.default_model = self.default_model.clone();
        }

        out.save_domain_files()?;
        Ok(())
    }

    /// Primary server configuration path (`$XDG_CONFIG_HOME/nuo-server/server.toml`).
    pub fn server_config_file_path() -> PathBuf {
        paths::get().server_config_file()
    }

    /// Primary client behavior configuration path (`$XDG_CONFIG_HOME/nuo-server/client.toml`).
    pub fn client_config_file_path() -> PathBuf {
        paths::get().client_config_file()
    }

    /// Primary agent configuration path (`$XDG_CONFIG_HOME/nuo-server/agent.toml`).
    pub fn agent_config_file_path() -> PathBuf {
        paths::get().agent_config_file()
    }
}

pub use nuo_protocol::HookEventKind;
#[cfg(test)]
pub use nuo_protocol::{RemoteModelMetadata, SecretString};

#[cfg(test)]
pub(crate) mod tests;
