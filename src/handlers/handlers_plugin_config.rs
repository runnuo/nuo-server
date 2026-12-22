//! Authoritative query/update boundary for per-plugin configuration.
//!
//! Every plugin that declares a `[config]` schema in its manifest is
//! configurable here. The handler validates an update against the plugin's own
//! schema, persists non-secret values to `agent.toml` (`[plugins.<id>]`) and
//! secrets to `credentials.toml`, hot-applies the resolved map to the shared
//! handle the host reads on the next tool call, and replies with the effective
//! view. None of it names a plugin or a field.

use crate::composition::plugin_config::{resolve_plugin_config, view};
use nuo_persistence::config::{Config, Credentials};
use nuo_protocol::{
    AgentResponse, PluginConfigUpdate, PluginConfigView, PluginSecretUpdate, SecretString,
    SharedPluginConfig,
};
use tokio::sync::mpsc;

/// Reply with the effective configuration of every configurable plugin.
pub fn query(
    config: &Config,
    shared: &SharedPluginConfig,
    resp_tx: &mpsc::UnboundedSender<AgentResponse>,
) {
    let credentials = Credentials::load();
    let views: Vec<PluginConfigView> = nuo_plugin_host::lifecycle::installed_tool_config_schemas()
        .into_iter()
        .map(|(plugin_id, schema)| {
            let revision = shared.revision(&plugin_id);
            view(&plugin_id, &schema, revision, config, &credentials)
        })
        .collect();
    let _ = resp_tx.send(AgentResponse::PluginConfigSnapshot(views));
}

fn fail(resp_tx: &mpsc::UnboundedSender<AgentResponse>, message: impl Into<String>) {
    let _ = resp_tx.send(AgentResponse::Error(message.into()));
}

/// Apply one revisioned update to one plugin's configuration.
///
/// Values and secrets may arrive together: both are validated first, then
/// persisted, then hot-applied, so a rejected update changes nothing and an
/// accepted one is atomic for the next tool call.
pub async fn update(
    config: &mut Config,
    shared: &SharedPluginConfig,
    update: PluginConfigUpdate,
    resp_tx: &mpsc::UnboundedSender<AgentResponse>,
) {
    let plugin_id = update.plugin_id.trim().to_ascii_lowercase();
    let Some(schema) = nuo_plugin_host::lifecycle::installed_tool_config_schema(&plugin_id) else {
        fail(
            resp_tx,
            format!(
                "No installed plugin `{plugin_id}` declares a configuration schema; nothing to update."
            ),
        );
        return;
    };
    if update.expected_revision != shared.revision(&plugin_id) {
        fail(
            resp_tx,
            format!(
                "Plugin `{plugin_id}` configuration changed concurrently (expected revision {}, current {}). Refresh and retry.",
                update.expected_revision,
                shared.revision(&plugin_id)
            ),
        );
        return;
    }
    if update.values.is_empty() && update.secrets.is_empty() {
        fail(resp_tx, "Empty plugin configuration update".to_string());
        return;
    }

    // Validate the whole patch before any of it touches disk or memory.
    let mut next_values = config.plugins.get(&plugin_id).cloned().unwrap_or_default();
    for (field_id, value) in &update.values {
        let Some(field) = schema.field(field_id) else {
            fail(
                resp_tx,
                format!("Plugin `{plugin_id}` declares no setting `{field_id}`"),
            );
            return;
        };
        if field.is_secret() {
            fail(
                resp_tx,
                format!(
                    "Setting `{field_id}` is a secret; send it through the secret channel, never through values"
                ),
            );
            return;
        }
        if value.is_null() {
            // `null` clears the stored override so the schema default applies
            // again; it is never a value to validate.
            next_values.remove(field_id);
            continue;
        }
        if let Err(error) = schema.validate_value(field, value) {
            fail(resp_tx, error);
            return;
        }
        next_values.insert(field_id.clone(), value.clone());
    }
    for PluginSecretUpdate { field, .. } in &update.secrets {
        let Some(declared) = schema.field(field) else {
            fail(
                resp_tx,
                format!("Plugin `{plugin_id}` declares no setting `{field}`"),
            );
            return;
        };
        if !declared.is_secret() {
            fail(
                resp_tx,
                format!("Setting `{field}` is not a secret; send it through the values channel"),
            );
            return;
        }
    }

    if !update.values.is_empty() {
        let previous = if next_values.is_empty() {
            config.plugins.remove(&plugin_id)
        } else {
            config.plugins.insert(plugin_id.clone(), next_values)
        };
        if let Err(error) = config.save_plugin_table(&plugin_id) {
            match previous {
                Some(values) => {
                    config.plugins.insert(plugin_id.clone(), values);
                }
                None => {
                    config.plugins.remove(&plugin_id);
                }
            }
            fail(
                resp_tx,
                format!("Could not save `[plugins.{plugin_id}]` to agent.toml: {error}"),
            );
            return;
        }
    }

    if !update.secrets.is_empty() {
        let mut credentials = Credentials::load();
        for PluginSecretUpdate { field, value } in &update.secrets {
            let value = value.trim();
            credentials.set_plugin_secret(
                &plugin_id,
                field,
                (!value.is_empty()).then(|| SecretString::new(value.to_string())),
            );
        }
        if let Err(error) = credentials.save() {
            fail(
                resp_tx,
                format!("Could not save plugin credential: {error}"),
            );
            return;
        }
    }

    let credentials = Credentials::load();
    let resolved = resolve_plugin_config(
        &plugin_id,
        &schema,
        config.plugins.get(&plugin_id),
        &credentials,
    );
    let revision = shared.replace(&plugin_id, resolved.runtime);
    let _ = resp_tx.send(AgentResponse::PluginConfigUpdated(view(
        &plugin_id,
        &schema,
        revision,
        config,
        &credentials,
    )));
}

#[cfg(test)]
#[allow(clippy::await_holding_lock)]
mod tests {
    use super::*;
    use nuo_protocol::{
        PluginConfigCondition, PluginConfigField, PluginConfigFieldKind, PluginConfigGroup,
        PluginConfigOption, PluginConfigSchema, PluginRuntimeConfig, PluginSecretState,
        SharedPluginConfig,
    };
    use serde_json::json;
    use std::collections::BTreeMap;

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

    /// The rules under test are schema-driven, so the fixture is a schema with
    /// one enum, one conditional secret and one bounded number — the same
    /// shape any plugin with a selectable backend declares.
    fn schema() -> PluginConfigSchema {
        PluginConfigSchema {
            groups: vec![PluginConfigGroup {
                id: "search".into(),
                title: "Search".into(),
                description: String::new(),
            }],
            fields: vec![
                PluginConfigField {
                    id: "search.provider".into(),
                    group: "search".into(),
                    label: "Provider".into(),
                    description: String::new(),
                    kind: PluginConfigFieldKind::Enum,
                    default: Some(json!("keyless")),
                    options: vec![
                        PluginConfigOption {
                            id: "keyless".into(),
                            label: "Keyless".into(),
                            description: String::new(),
                        },
                        PluginConfigOption {
                            id: "hosted".into(),
                            label: "Hosted".into(),
                            description: String::new(),
                        },
                    ],
                    min: None,
                    max: None,
                    step: None,
                    unit: None,
                    env: None,
                    when: None,
                    required: false,
                },
                PluginConfigField {
                    id: "search.hosted.token".into(),
                    group: "search".into(),
                    label: "API token".into(),
                    description: String::new(),
                    kind: PluginConfigFieldKind::Secret,
                    default: None,
                    options: Vec::new(),
                    min: None,
                    max: None,
                    step: None,
                    unit: None,
                    env: None,
                    when: Some(PluginConfigCondition {
                        field: "search.provider".into(),
                        equals: json!("hosted"),
                    }),
                    required: true,
                },
                PluginConfigField {
                    id: "timeout_secs".into(),
                    group: "search".into(),
                    label: "Timeout".into(),
                    description: String::new(),
                    kind: PluginConfigFieldKind::Number,
                    default: Some(json!(20)),
                    options: Vec::new(),
                    min: Some(1.0),
                    max: Some(120.0),
                    step: Some(5.0),
                    unit: Some("s".into()),
                    env: None,
                    when: None,
                    required: false,
                },
            ],
        }
    }

    #[test]
    fn resolution_applies_defaults_and_resolves_secrets_env_first() {
        let schema = schema();
        let mut stored = BTreeMap::new();
        stored.insert("search.provider".to_string(), json!("hosted"));
        let mut credentials = Credentials::default();
        credentials.set_plugin_secret(
            "demo",
            "search.hosted.token",
            Some(SecretString::new("sk-stored")),
        );

        let resolved = resolve_plugin_config("demo", &schema, Some(&stored), &credentials);
        assert_eq!(resolved.runtime.values["search.provider"], json!("hosted"));
        assert_eq!(
            resolved.runtime.values["timeout_secs"],
            json!(20),
            "an absent stored value falls back to the schema default"
        );
        assert_eq!(
            resolved.secrets["search.hosted.token"],
            PluginSecretState::Stored
        );
        assert_eq!(
            resolved
                .runtime
                .secrets
                .get("search.hosted.token")
                .map(|s| s.expose_secret()),
            Some("sk-stored")
        );
        assert!(schema.group_ready(&resolved.runtime, "search"));
    }

    #[test]
    fn an_invalid_stored_value_falls_back_instead_of_bricking_the_plugin() {
        let schema = schema();
        let mut stored = BTreeMap::new();
        stored.insert("search.provider".to_string(), json!("retired-vendor"));
        stored.insert("timeout_secs".to_string(), json!(9_999));
        stored.insert("not.declared".to_string(), json!("ignored"));
        let resolved =
            resolve_plugin_config("demo", &schema, Some(&stored), &Credentials::default());
        assert_eq!(
            resolved.runtime.values["search.provider"],
            json!("keyless"),
            "a value the schema no longer offers falls back to the default"
        );
        assert_eq!(
            resolved.runtime.values["timeout_secs"],
            json!(20),
            "an out-of-bounds stored number falls back to the schema default"
        );
        assert!(!resolved.runtime.values.contains_key("not.declared"));
    }

    #[test]
    fn a_secret_in_agent_toml_is_never_treated_as_a_value() {
        let schema = schema();
        let mut stored = BTreeMap::new();
        stored.insert("search.hosted.token".to_string(), json!("sk-leaked"));
        let resolved =
            resolve_plugin_config("demo", &schema, Some(&stored), &Credentials::default());
        assert!(!resolved.runtime.values.contains_key("search.hosted.token"));
        assert_eq!(
            resolved.secrets["search.hosted.token"],
            PluginSecretState::Missing
        );
    }

    #[test]
    fn the_view_reports_readiness_from_the_effective_state() {
        let schema = schema();
        let config = Config::default();
        let view = view("demo", &schema, 3, &config, &Credentials::default());
        assert_eq!(view.revision, 3);
        assert!(view.group_ready("search"));
        assert_eq!(
            view.secrets["search.hosted.token"],
            PluginSecretState::Missing
        );
    }

    /// Write an installed tool manifest declaring the fixture schema, so the
    /// handler's manifest lookup sees a real package on disk.
    fn install_fixture(id: &str) {
        let dir = nuo_host::paths::get().config_dir.join("tools").join(id);
        std::fs::create_dir_all(&dir).unwrap();
        let manifest = json!({
            "schema_version": 1,
            "id": id,
            "config": schema(),
        });
        std::fs::write(dir.join("tool.toml"), toml::to_string(&manifest).unwrap()).unwrap();
    }

    async fn updated(rx: &mut mpsc::UnboundedReceiver<AgentResponse>) -> PluginConfigView {
        match rx.recv().await {
            Some(AgentResponse::PluginConfigUpdated(view)) => view,
            other => panic!("expected a plugin config update, got {other:?}"),
        }
    }

    async fn error_of(rx: &mut mpsc::UnboundedReceiver<AgentResponse>) -> String {
        match rx.recv().await {
            Some(AgentResponse::Error(message)) => message,
            other => panic!("expected an error, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_revisioned_update_persists_and_hot_applies_both_channels() {
        let (_sandbox, _root) = sandbox();
        install_fixture("demo");
        let mut config = Config::default();
        let shared = SharedPluginConfig::new(BTreeMap::from([(
            "demo".to_string(),
            PluginRuntimeConfig {
                values: schema().defaults(),
                secrets: BTreeMap::new(),
            },
        )]));
        let (tx, mut rx) = mpsc::unbounded_channel();

        // Query reports the installed plugin from its manifest.
        query(&config, &shared, &tx);
        let Some(AgentResponse::PluginConfigSnapshot(views)) = rx.recv().await else {
            panic!("expected a snapshot");
        };
        assert_eq!(views.len(), 1);
        assert_eq!(views[0].plugin_id, "demo");
        assert_eq!(views[0].revision, 0);
        assert!(
            views[0].group_ready("search"),
            "the default backend is keyless, so the page is ready on a fresh install"
        );

        // One update may carry a value and the secret it unlocks.
        update(
            &mut config,
            &shared,
            PluginConfigUpdate {
                plugin_id: "demo".into(),
                expected_revision: 0,
                values: BTreeMap::from([("search.provider".to_string(), json!("hosted"))]),
                secrets: vec![PluginSecretUpdate {
                    field: "search.hosted.token".into(),
                    value: " sk-live ".into(),
                }],
            },
            &tx,
        )
        .await;
        let first = updated(&mut rx).await;
        assert_eq!(first.revision, 1);
        assert_eq!(first.values["search.provider"], json!("hosted"));
        assert_eq!(
            first.secrets["search.hosted.token"],
            PluginSecretState::Stored
        );
        assert!(first.group_ready("search"));

        // The plugin process sees the merged map, secret included.
        let wire = shared.get("demo").wire();
        assert_eq!(wire["search.provider"], json!("hosted"));
        assert_eq!(wire["search.hosted.token"], json!("sk-live"));
        // Non-secret values land in agent.toml; the secret never does.
        let agent = std::fs::read_to_string(nuo_host::paths::get().config_dir.join("agent.toml"))
            .expect("agent.toml written");
        assert!(agent.contains("search.provider"), "{agent}");
        assert!(
            !agent.contains("sk-live"),
            "a secret must never reach agent.toml"
        );
        let credentials = Credentials::load();
        assert_eq!(
            credentials
                .plugin_secret("demo", "search.hosted.token")
                .map(|s| s.expose_secret()),
            Some("sk-live")
        );

        // A stale revision is refused and changes nothing.
        update(
            &mut config,
            &shared,
            PluginConfigUpdate {
                plugin_id: "demo".into(),
                expected_revision: 0,
                values: BTreeMap::from([("timeout_secs".to_string(), json!(60))]),
                secrets: Vec::new(),
            },
            &tx,
        )
        .await;
        assert!(error_of(&mut rx).await.contains("changed concurrently"));
        assert_eq!(shared.revision("demo"), 1);
        assert_eq!(config.plugins["demo"]["search.provider"], json!("hosted"));

        // Clearing a value restores the schema default; clearing a secret
        // removes it from the credential store.
        update(
            &mut config,
            &shared,
            PluginConfigUpdate {
                plugin_id: "demo".into(),
                expected_revision: 1,
                values: BTreeMap::from([
                    ("search.provider".to_string(), serde_json::Value::Null),
                    ("timeout_secs".to_string(), json!(60)),
                ]),
                secrets: vec![PluginSecretUpdate {
                    field: "search.hosted.token".into(),
                    value: String::new(),
                }],
            },
            &tx,
        )
        .await;
        let second = updated(&mut rx).await;
        assert_eq!(second.revision, 2);
        assert_eq!(second.values["search.provider"], json!("keyless"));
        assert_eq!(second.values["timeout_secs"], json!(60));
        assert_eq!(
            second.secrets["search.hosted.token"],
            PluginSecretState::Missing
        );
        assert!(
            Credentials::load()
                .plugin_secret("demo", "search.hosted.token")
                .is_none()
        );
    }

    #[tokio::test]
    async fn invalid_updates_are_refused_before_anything_is_written() {
        let (_sandbox, _root) = sandbox();
        install_fixture("demo");
        let mut config = Config::default();
        let shared = SharedPluginConfig::new(BTreeMap::from([(
            "demo".to_string(),
            PluginRuntimeConfig::default(),
        )]));
        let (tx, mut rx) = mpsc::unbounded_channel();

        // Unknown plugin.
        update(
            &mut config,
            &shared,
            PluginConfigUpdate {
                plugin_id: "not-installed".into(),
                expected_revision: 0,
                values: BTreeMap::from([("timeout_secs".to_string(), json!(30))]),
                ..Default::default()
            },
            &tx,
        )
        .await;
        assert!(error_of(&mut rx).await.contains("No installed plugin"));

        // Undeclared field, out-of-bounds number, secret on the values channel,
        // non-secret on the secret channel, and an empty patch.
        for (case, patch) in [
            (
                "no setting",
                PluginConfigUpdate {
                    plugin_id: "demo".into(),
                    expected_revision: 0,
                    values: BTreeMap::from([("not.a.field".to_string(), json!(1))]),
                    ..Default::default()
                },
            ),
            (
                "at most",
                PluginConfigUpdate {
                    plugin_id: "demo".into(),
                    expected_revision: 0,
                    values: BTreeMap::from([("timeout_secs".to_string(), json!(9_999))]),
                    ..Default::default()
                },
            ),
            (
                "secret channel",
                PluginConfigUpdate {
                    plugin_id: "demo".into(),
                    expected_revision: 0,
                    values: BTreeMap::from([("search.hosted.token".to_string(), json!("sk"))]),
                    ..Default::default()
                },
            ),
            (
                "not a secret",
                PluginConfigUpdate {
                    plugin_id: "demo".into(),
                    expected_revision: 0,
                    secrets: vec![PluginSecretUpdate {
                        field: "timeout_secs".into(),
                        value: "30".into(),
                    }],
                    ..Default::default()
                },
            ),
            (
                "Empty",
                PluginConfigUpdate {
                    plugin_id: "demo".into(),
                    expected_revision: 0,
                    ..Default::default()
                },
            ),
        ] {
            update(&mut config, &shared, patch, &tx).await;
            let message = error_of(&mut rx).await;
            assert!(message.contains(case), "expected `{case}` in `{message}`");
        }
        assert!(config.plugins.is_empty(), "no rejected patch persisted");
        assert_eq!(shared.revision("demo"), 0);
    }
}
