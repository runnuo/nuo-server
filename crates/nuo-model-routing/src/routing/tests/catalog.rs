//! Model catalog construction, pruning, recency, and hygiene valves.

use super::*;

// helpers

#[test]
fn catalog_builds_from_the_state_store_only() {
    let _sandbox = sandboxed_paths();
    let instances = Connections {
        connections: vec![instance("deepseek", Some("deepseek-api"))],
    };
    instances.save().unwrap();
    let entries = build_routes();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].id, "deepseek");
    // A config without any provider info still derives from the store.
    let _empty = build_routes();
}

#[test]
fn prune_stale_models_prunes_favorites_and_usage_and_default_model() {
    let _sandbox = sandboxed_paths();
    let mut conn = instance("my-custom", None);
    conn.models.filter = Some(nuo_persistence::connections::ConnectionFilterPolicy::Named(
        nuo_persistence::connections::NamedFilterPolicy::All,
    ));
    conn.models.include = vec![
        nuo_protocol::model::DeclaredModel {
            id: "model-a".to_string(),
            ..Default::default()
        },
        nuo_protocol::model::DeclaredModel {
            id: "model-b".to_string(),
            ..Default::default()
        },
    ];
    let connections = Connections {
        connections: vec![conn],
    };
    connections.save().unwrap();

    let mut config = Config {
        default_connection: "my-custom".to_string(),
        default_model: Some("model-deleted".to_string()),
        favorites: vec!["model-a".to_string(), "model-deleted".to_string()],
        ..Default::default()
    };

    let mut usage = nuo_persistence::connection_usage::ConnectionUsage::default();
    usage.record("my-custom");
    usage.record("deleted-connection");
    usage.record_model("my-custom", "model-a");
    usage.record_model("my-custom", "model-deleted");
    usage.record_model("deleted-connection", "model-deleted");

    let db = nuo_persistence::db::PersistenceHandle::open(&nuo_host::paths::get(), None).unwrap();
    use nuo_persistence::connection_usage::ConnectionUsage;
    ConnectionUsage::update(&db, |current| {
        *current = usage;
        true
    })
    .unwrap();
    let changed = super::prune_stale_models(&db, &mut config);
    let usage = ConnectionUsage::load_from(&db).unwrap();
    assert!(changed);

    // Favorites pruned of non-existent model
    assert_eq!(config.favorites, vec!["model-a"]);
    // default_model reset since it was deleted
    assert_eq!(config.default_model, None);

    // Usage pruned of deleted connection and deleted models
    assert!(usage.recency_of("my-custom") > 0);
    assert_eq!(usage.recency_of("deleted-connection"), 0);
    assert!(usage.model_recency("my-custom", "model-a") > 0);
    assert_eq!(usage.model_recency("my-custom", "model-deleted"), 0);
    assert_eq!(
        usage.model_recency("deleted-connection", "model-deleted"),
        0
    );
    assert_eq!(usage.last_model_for("my-custom"), None);
    assert_eq!(usage.last_model_for("deleted-connection"), None);
}

#[test]
fn model_recency_isolation_across_same_preset_connections() {
    let _sandbox = sandboxed_paths();
    register_mock_provider(
        "test-open-relay-recency",
        "https://relay.example.com",
        WireProtocol::OpenAiChatCompletions,
        &[],
        nuo_protocol::CatalogShape::OpenAi,
    );
    let mut conn1 = instance("conn-1", Some("test-open-relay-recency"));
    conn1.models.include = vec![nuo_protocol::model::DeclaredModel {
        id: "shared-model".to_string(),
        ..Default::default()
    }];

    let mut conn2 = instance("conn-2", Some("test-open-relay-recency"));
    conn2.models.include = vec![nuo_protocol::model::DeclaredModel {
        id: "shared-model".to_string(),
        ..Default::default()
    }];

    let connections = Connections {
        connections: vec![conn1, conn2],
    };
    connections.save().unwrap();

    let config = Config {
        default_connection: "conn-1".to_string(),
        ..Default::default()
    };

    let mut usage = nuo_persistence::connection_usage::ConnectionUsage::default();
    // User activates shared-model on conn-1 only
    usage.record("conn-1");
    usage.record_model("conn-1", "shared-model");

    let snapshot = super::build_picker_state(&config, &usage);
    let row1 = snapshot
        .rows
        .iter()
        .find(|r| r.id == "conn-1")
        .expect("row1");
    let row2 = snapshot
        .rows
        .iter()
        .find(|r| r.id == "conn-2")
        .expect("row2");

    let model1 = row1
        .model_info
        .iter()
        .find(|m| m.model == "shared-model")
        .expect("conn-1 shared-model");
    let model2 = row2
        .model_info
        .iter()
        .find(|m| m.model == "shared-model")
        .expect("conn-2 shared-model");

    // conn-1 has last_used_ms recorded
    assert!(
        model1.last_used_ms.is_some(),
        "conn-1 shared-model must have recency"
    );
    // conn-2 must NOT have last_used_ms set!
    assert_eq!(
        model2.last_used_ms, None,
        "conn-2 shared-model must NOT inherit conn-1 recency"
    );
}

#[tokio::test]
async fn etag_matching_stale_renews_timestamp() {
    let _sandbox = sandboxed_paths();
    let conn = instance("test-etag-conn", Some("openai"));
    let connections = Connections {
        connections: vec![conn],
    };
    connections.save().unwrap();

    let mut cache = RemoteCatalogCache::default();
    let source_identity =
        source_identity_for_connection(connections.get("test-etag-conn").unwrap(), &cache).unwrap();
    cache.model_lists.insert(
        "test-etag-conn".to_string(),
        ModelListCacheState {
            etag: Some("etag-abc".to_string()),
            client_version: env!("CARGO_PKG_VERSION").to_string(),
            source_identity,
            refreshed_at_ms: 1000, // very stale
            refresh_failed: false,
        },
    );
    cache.save().unwrap();

    let outcome = refresh_connection_models_for_etag("test-etag-conn", "etag-abc").await;
    assert!(!outcome.changed);
    assert!(outcome.failures.is_empty());

    let reloaded = RemoteCatalogCache::load();
    let state = reloaded.model_lists.get("test-etag-conn").unwrap();
    assert_eq!(state.etag.as_deref(), Some("etag-abc"));
    assert!(state.refreshed_at_ms > 1000);
}

#[tokio::test]
async fn catalog_sync_never_resurrects_deleted_connection() {
    let _sandbox = sandboxed_paths();
    // Do NOT add "deleted-conn" to Connections
    let connections = Connections {
        connections: Vec::new(),
    };
    connections.save().unwrap();

    let mut locked_cache = RemoteCatalogCache::lock().await.unwrap();
    locked_cache.remove_connection("deleted-conn");
    locked_cache.save().unwrap();

    let outcome = sync_connection_routes("deleted-conn").await;
    assert!(!outcome.changed);

    let final_cache = RemoteCatalogCache::load();
    assert!(!final_cache.connection_models.contains_key("deleted-conn"));
    assert!(!final_cache.model_lists.contains_key("deleted-conn"));
}

#[test]
fn adr0199_preset_scope_and_instance_scope_cascade() {
    use nuo_persistence::model_providers::ModelProviders;
    ensure_test_init();

    let mut providers = ModelProviders::default();
    let ds_preset = providers.get_or_create_mut("deepseek-api");
    ds_preset.include.push(nuo_protocol::model::DeclaredModel {
        id: "deepseek-preset-preview".to_string(),
        ..Default::default()
    });
    // Preset excludes deepseek-chat
    ds_preset.exclude.push("deepseek-chat".to_string());

    let mut conn1 = instance("ds-work", Some("deepseek-api"));
    // Connection instance excludes deepseek-coder
    conn1.models.exclude.push("deepseek-coder".to_string());
    // Connection instance includes an instance-specific model
    conn1
        .models
        .include
        .push(nuo_protocol::model::DeclaredModel {
            id: "deepseek-instance-private".to_string(),
            ..Default::default()
        });

    let models1 = route_models(&conn1, &RemoteCatalogCache::default(), &providers);
    assert!(
        models1.contains(&"deepseek-preset-preview".to_string()),
        "preset include present"
    );
    assert!(
        models1.contains(&"deepseek-instance-private".to_string()),
        "instance include present"
    );
    assert!(
        !models1.contains(&"deepseek-chat".to_string()),
        "preset exclude applied"
    );
    assert!(
        !models1.contains(&"deepseek-coder".to_string()),
        "instance exclude applied"
    );

    // Second connection with same preset inherits preset include/exclude, but not instance1's deltas
    let conn2 = instance("ds-personal", Some("deepseek-api"));
    let models2 = route_models(&conn2, &RemoteCatalogCache::default(), &providers);
    assert!(models2.contains(&"deepseek-preset-preview".to_string()));
    assert!(!models2.contains(&"deepseek-chat".to_string()));
    assert!(!models2.contains(&"deepseek-instance-private".to_string()));
}
