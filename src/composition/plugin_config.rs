//! Resolution of plugin configuration into the map a plugin process receives.
//!
//! The platform never interprets a field: every key, default, bound, option
//! list and visibility rule comes from the schema the plugin declares in its
//! own manifest. What lives here is the mechanism shared by every plugin:
//! schema defaults overlaid with the stored values from `agent.toml`, secret
//! fields resolved from the declared environment variable or the credential
//! store, and a view for settings clients that carries presence — never
//! secret text.

use std::collections::BTreeMap;
use std::sync::{Mutex, OnceLock};

use nuo_persistence::config::{Config, Credentials};
use nuo_protocol::{
    PluginConfigSchema, PluginConfigView, PluginRuntimeConfig, PluginSecretState, SecretString,
};
use serde_json::Value;

/// Resolved configuration for one plugin.
pub(crate) struct ResolvedPluginConfig {
    /// What the plugin process receives: non-secret values with defaults
    /// applied plus resolved secrets.
    pub runtime: PluginRuntimeConfig,
    /// What a settings client may see of the secret fields.
    pub secrets: BTreeMap<String, PluginSecretState>,
}

/// Resolve one plugin's configuration.
///
/// Stored keys that the schema no longer declares, values that no longer
/// validate, and secrets written into `agent.toml` are dropped with a warning
/// rather than failing the session: a plugin upgrade must not brick a server
/// because a vendor was retired.
pub(crate) fn resolve_plugin_config(
    plugin_id: &str,
    schema: &PluginConfigSchema,
    stored: Option<&BTreeMap<String, Value>>,
    credentials: &Credentials,
) -> ResolvedPluginConfig {
    let mut values = schema.defaults();
    for (id, value) in stored.into_iter().flatten() {
        let Some(field) = schema.field(id) else {
            tracing::warn!(plugin = %plugin_id, field = %id, "stored plugin setting is not declared by the schema; ignored");
            continue;
        };
        if field.is_secret() {
            tracing::warn!(plugin = %plugin_id, field = %id, "secret stored in agent.toml; ignored (secrets belong to credentials.toml)");
            continue;
        }
        if let Err(error) = schema.validate_value(field, value) {
            tracing::warn!(plugin = %plugin_id, field = %id, %error, "stored plugin setting is invalid; default applied");
            continue;
        }
        values.insert(id.clone(), value.clone());
    }

    let mut secrets = BTreeMap::new();
    let mut states = BTreeMap::new();
    for field in schema.fields.iter().filter(|field| field.is_secret()) {
        let from_env = field
            .env
            .as_deref()
            .and_then(|name| std::env::var(name).ok())
            .filter(|value| !value.trim().is_empty());
        if let Some(value) = from_env {
            secrets.insert(field.id.clone(), SecretString::new(value));
            states.insert(field.id.clone(), PluginSecretState::Environment);
        } else if let Some(secret) = credentials.plugin_secret(plugin_id, &field.id) {
            secrets.insert(field.id.clone(), secret.clone());
            states.insert(field.id.clone(), PluginSecretState::Stored);
        } else {
            states.insert(field.id.clone(), PluginSecretState::Missing);
        }
    }

    ResolvedPluginConfig {
        runtime: PluginRuntimeConfig { values, secrets },
        secrets: states,
    }
}

/// The effective settings view of one plugin.
pub(crate) fn view(
    plugin_id: &str,
    schema: &PluginConfigSchema,
    revision: u64,
    config: &Config,
    credentials: &Credentials,
) -> PluginConfigView {
    let resolved = resolve_plugin_config(
        plugin_id,
        schema,
        config.plugins.get(plugin_id),
        credentials,
    );
    PluginConfigView {
        plugin_id: plugin_id.to_string(),
        revision,
        schema: schema.clone(),
        values: resolved.runtime.values,
        secrets: resolved.secrets,
    }
}

/// Resolve every installed plugin that declares a schema — the initial map the
/// host shares with mounted tool plugins.
pub(crate) fn resolve_installed(
    schemas: &[(String, PluginConfigSchema)],
    config: &Config,
    credentials: &Credentials,
) -> BTreeMap<String, PluginRuntimeConfig> {
    schemas
        .iter()
        .map(|(plugin_id, schema)| {
            let resolved = resolve_plugin_config(
                plugin_id,
                schema,
                config.plugins.get(plugin_id),
                credentials,
            );
            (plugin_id.clone(), resolved.runtime)
        })
        .collect()
}

/// The process-wide resolved plugin configuration handle for this server
/// instance, seeded on first use from what is on disk.
///
/// One server owns one installation directory, so one handle serves every
/// session: a settings change applied through one attached client reaches the
/// next tool call of every session, not only the session that made it. The
/// registry is keyed by the config directory so independent instances (and
/// parallel tests with their own sandbox) never share state.
pub(crate) fn shared() -> nuo_protocol::SharedPluginConfig {
    static REGISTRY: OnceLock<
        Mutex<BTreeMap<std::path::PathBuf, nuo_protocol::SharedPluginConfig>>,
    > = OnceLock::new();
    let key = nuo_host::paths::get().config_dir;
    let registry = REGISTRY.get_or_init(|| Mutex::new(BTreeMap::new()));
    let mut guard = registry
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    guard
        .entry(key)
        .or_insert_with(|| {
            let config = Config::load();
            let credentials = Credentials::load();
            let schemas = nuo_plugin_host::lifecycle::installed_tool_config_schemas();
            nuo_protocol::SharedPluginConfig::new(resolve_installed(
                &schemas,
                &config,
                &credentials,
            ))
        })
        .clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sandbox() -> (nuo_host::paths::TestDirsGuard, tempfile::TempDir) {
        let root = tempfile::tempdir().unwrap();
        let dirs = nuo_host::paths::Dirs {
            config_dir: root.path().join("config"),
            data_dir: root.path().join("data"),
            state_dir: root.path().join("state"),
            cache_dir: root.path().join("cache"),
            runtime_dir: None,
        };
        let guard = nuo_host::paths::TestDirsGuard::install(dirs);
        std::fs::create_dir_all(nuo_host::paths::get().config_dir).unwrap();
        (guard, root)
    }

    /// One handle per server installation: a change applied through the handle
    /// a session holds is the change every other session reads.
    #[test]
    fn the_shared_handle_is_one_per_config_directory() {
        let (_guard, _root) = sandbox();
        let first = shared();
        let second = shared();
        let updated = nuo_protocol::PluginRuntimeConfig {
            values: BTreeMap::from([("timeout_secs".to_string(), serde_json::json!(30))]),
            secrets: BTreeMap::new(),
        };
        assert_eq!(first.replace("demo", updated.clone()), 1);
        assert_eq!(second.revision("demo"), 1);
        assert_eq!(second.get("demo"), updated);
    }

    /// Two installations never share resolved configuration.
    ///
    /// Each sandbox holds the process-wide [`nuo_host::paths::TestDirsGuard`],
    /// so the first guard must be dropped before installing the second: the
    /// guard is a non-reentrant mutex and re-installing on the same thread
    /// deadlocks.
    #[test]
    fn separate_config_directories_get_separate_handles() {
        let first = {
            let (_a_guard, _a_root) = sandbox();
            let first = shared();
            first.replace("demo", nuo_protocol::PluginRuntimeConfig::default());
            assert_eq!(first.revision("demo"), 1);
            first
        };

        let (_b_guard, _b_root) = sandbox();
        let second = shared();
        assert_eq!(
            second.revision("demo"),
            0,
            "a different installation directory has its own handle"
        );
        drop(first);
    }
}
