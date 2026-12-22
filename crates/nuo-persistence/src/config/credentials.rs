//! Secret credentials storage: connection API keys and plugin secrets.
use nuo_host::fsutil;
use nuo_host::paths;
use nuo_protocol::SecretString;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

/// Provider API keys split out of `config.toml` into their own
/// `credentials.toml` (written `rw-------` via [`nuo_host::fsutil`]). This is the
/// **secret** half of provider configuration: `config.toml` holds the
/// *behavior*, `providers.toml` the instance *declarations*, and this file the
/// *keys* — so the other two files can be shared, screenshotted, or
/// version-controlled without leaking credentials.
///
/// Credentials are keyed by **provider instance**, never by route — a route
/// is a derived model path, not a security master. One instance has
/// exactly one API-key credential:
///
/// ```toml
/// [providers]
/// deepseek = "sk-..."
/// ```
///
/// OAuth logins do **not** live here; their access/refresh token sets are
/// runtime state in `auth.toml` (`[tokens.<connection-id>]`), also keyed by
/// exact connection id.
///
/// Resolution precedence is **`api_key_env` env var > credentials.toml**: the
/// instance declares an optional `api_key_env` (a variable *name*) in
/// `providers.toml`; the catalog resolves env-first, then this file. The map
/// is a `BTreeMap` for stable, diff-friendly serialisation. Unknown tables
/// (e.g. the pre-refactor `[builtins.<id>]` / `[user.<id>]` sections) are
/// tolerated and ignored so a not-yet-migrated file keeps loading.
/// Credentials split out of `config.toml` into their own `credentials.toml`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Credentials {
    /// API keys keyed by connection id.
    #[serde(default)]
    pub connections: BTreeMap<String, SecretString>,
    /// Plugin secrets keyed by plugin id, then by the secret field id the
    /// plugin's schema declares:
    ///
    /// ```toml
    /// [plugins.web]
    /// "search.serper.token" = "sk-..."
    /// ```
    ///
    /// Keying by (plugin, field) keeps one plugin's credentials out of
    /// another's reach and lets a provider switch retain the keys of the
    /// providers it moved away from.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub plugins: BTreeMap<String, BTreeMap<String, SecretString>>,
}

impl Credentials {
    fn path() -> PathBuf {
        paths::get().credentials_file()
    }

    /// Read `credentials.toml` from `$XDG_STATE_HOME/nuo-server/credentials.toml`.
    pub fn load() -> Self {
        let path = Self::path();
        let Ok(content) = fs::read_to_string(&path) else {
            return Self::default();
        };
        match toml::from_str::<Self>(&content) {
            Ok(credentials) => credentials,
            Err(e) => {
                tracing::warn!(
                    path = %path.display(),
                    error = %e,
                    "could not parse credentials file; ignoring",
                );
                Self::default()
            }
        }
    }

    /// Persist atomically with owner-only permissions (0600) via
    /// [`nuo_host::fsutil::atomic_write_bytes`].
    pub fn save(&self) -> Result<(), Box<dyn std::error::Error>> {
        let bytes = toml::to_string_pretty(self)?.into_bytes();
        fsutil::atomic_write_bytes(&Self::path(), &bytes)?;
        Ok(())
    }

    /// The credential for `connection_id`, if set and non-empty.
    pub fn api_key(&self, connection_id: &str) -> Option<&SecretString> {
        self.connections
            .get(connection_id)
            .filter(|k| !k.expose_secret().trim().is_empty())
    }

    /// The stored secret for `plugin_id`'s `field_id`, if set and non-empty.
    pub fn plugin_secret(&self, plugin_id: &str, field_id: &str) -> Option<&SecretString> {
        self.plugins
            .get(plugin_id)?
            .get(field_id)
            .filter(|secret| !secret.expose_secret().trim().is_empty())
    }

    /// Set (or clear, with `None` or a blank value) one plugin secret.
    pub fn set_plugin_secret(
        &mut self,
        plugin_id: &str,
        field_id: &str,
        secret: Option<SecretString>,
    ) {
        match secret {
            Some(secret) if !secret.expose_secret().trim().is_empty() => {
                self.plugins
                    .entry(plugin_id.to_string())
                    .or_default()
                    .insert(field_id.to_string(), secret);
            }
            _ => {
                if let Some(fields) = self.plugins.get_mut(plugin_id) {
                    fields.remove(field_id);
                    if fields.is_empty() {
                        self.plugins.remove(plugin_id);
                    }
                }
            }
        }
    }

    /// Set (or clear) the credential for `connection_id`.
    pub fn set_api_key(&mut self, connection_id: &str, key: Option<SecretString>) {
        match key {
            Some(key) if !key.expose_secret().trim().is_empty() => {
                self.connections.insert(connection_id.to_string(), key);
            }
            _ => {
                self.connections.remove(connection_id);
            }
        }
    }

    /// Remove the credential for `connection_id`, if any.
    pub fn remove_api_key(&mut self, connection_id: &str) {
        self.connections.remove(connection_id);
    }
}
