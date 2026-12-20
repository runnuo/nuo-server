//! Route endpoints, credentials, reasoning settings, and protocol cascades.

use super::*;

/// The seed list the DeepSeek package declares, read through the registry rather
/// than from a compiled constant: the surface is a package now.
fn deepseek_seeds() -> Vec<String> {
    ensure_test_init();
    crate::model_provider_spec("deepseek")
        .expect("the embedded DeepSeek package resolves")
        .models
        .iter()
        .map(str::to_string)
        .collect()
}

#[test]
fn preset_connection_derives_models_from_the_preset() {
    let deepseek = instance("deepseek", Some("deepseek"));
    let models = route_models(&deepseek, &RemoteCatalogCache::default(), declarations());
    // DeepSeek is a Provider Plugin package; its seeds come from the manifest.
    assert_eq!(models, deepseek_seeds());
    // Catalog-enabled presets without a cache fall back to the snapshot.
    let openai = instance("openai", Some("openai"));
    assert!(!route_models(&openai, &RemoteCatalogCache::default(), declarations()).is_empty());
}

#[test]
fn openrouter_connection_derives_gateway_dialect_and_nex_seed() {
    let connection = instance("openrouter", Some("openrouter"));
    assert_eq!(
        route_models(&connection, &RemoteCatalogCache::default(), declarations()),
        vec!["nex-agi/nex-n2.5-pro:free"]
    );
    let channel = derive_channel(
        &connection,
        "nex-agi/nex-n2.5-pro:free",
        &inputs_of(
            &RemoteCatalogCache::default(),
            &RouteSettingsStore::default(),
            &Credentials::default(),
        ),
    )
    .unwrap();
    assert!(matches!(
        channel.transport,
        Transport::OpenAiChatCompletions {
            dialect: nuo_protocol::OpenAiChatDialect::NormalizedReasoning,
            ref base_url,
            ..
        } if base_url == "https://openrouter.ai/api/v1/chat/completions"
    ));
}

/// The Responses dialect belongs to the *endpoint*, never to the model id.
///
/// A DeepSeek model on an OpenAI-compatible relay speaks the relay's Standard
/// surface; only the native DeepSeek platform (`ProviderDialect::ReplayedReasoning`)
/// gets the DeepSeek dialect. Guessing from the id sent DeepSeek's nested tool
/// definitions to CommandCode's gateway, whose Zod schema expects the
/// flattened OpenAI shape and answered `400 expected string, received
/// undefined`.
#[test]
fn responses_dialect_is_provider_owned_not_model_derived() {
    let inputs = inputs_of(
        &RemoteCatalogCache::default(),
        &RouteSettingsStore::default(),
        &Credentials::default(),
    );

    let relay = instance("relay", Some("openrouter"));
    let channel = derive_channel(&relay, "nex-agi/nex-n2.5-pro:free", &inputs).unwrap();
    assert!(
        matches!(
            channel.transport,
            Transport::OpenAiChatCompletions {
                dialect: nuo_protocol::OpenAiChatDialect::NormalizedReasoning,
                ..
            }
        ),
        "a relay keeps its own dialect; a model id never selects one"
    );

    let native = instance("deepseek", Some("deepseek"));
    let channel = derive_channel(&native, "deepseek-flash", &inputs).unwrap();
    assert!(
        matches!(
            channel.transport,
            Transport::OpenAiResponses {
                dialect: OpenAiResponsesDialect::PlaintextReasoning,
                ..
            }
        ),
        "the native DeepSeek platform declares the DeepSeek dialect"
    );
}

/// Response statefulness is declared by the surface, never assumed from the
/// wire dialect.
///
/// A gateway may accept `store: true` and return a response id while keeping no
/// state: a turn anchored on `previous_response_id` then reaches the upstream as
/// a lone `tool` message with no preceding `tool_calls` and is rejected with
/// `400 Messages with role 'tool' must be a response to a preceding message
/// with 'tool_calls'`. Every surface that does not persist state declares
/// `Stateless`, which makes each request self-contained.
#[test]
fn responses_state_is_provider_declared_not_assumed() {
    let inputs = inputs_of(
        &RemoteCatalogCache::default(),
        &RouteSettingsStore::default(),
        &Credentials::default(),
    );

    let relay = instance("relay", Some("openrouter"));
    let channel = derive_channel(&relay, "nex-agi/nex-n2.5-pro:free", &inputs).unwrap();
    assert!(
        matches!(channel.transport, Transport::OpenAiChatCompletions { .. }),
        "a chat-completions relay carries no response state to assume"
    );

    let native = instance("deepseek", Some("deepseek"));
    let channel = derive_channel(&native, "deepseek-flash", &inputs).unwrap();
    assert!(
        matches!(
            channel.transport,
            Transport::OpenAiResponses {
                state: nuo_protocol::ResponsesState::Stateless,
                ..
            }
        ),
        "the native DeepSeek platform keeps no response state"
    );
}

#[test]
fn discovered_model_list_prefers_the_cache() {
    let mut cache = RemoteCatalogCache::default();
    cache.connection_models.insert(
        "deepseek".to_string(),
        vec!["deepseek-v4-flash".to_string()],
    );
    let deepseek = instance("deepseek", Some("deepseek"));
    assert_eq!(
        route_models(&deepseek, &cache, declarations()),
        vec!["deepseek-v4-flash"]
    );
}

#[test]
fn declared_extra_models_union_after_the_derived_set() {
    let mut deepseek = instance("ds-personal", Some("deepseek"));
    deepseek.models.include = vec![nuo_persistence::connections::DeclaredModel {
        id: "deepseek-v4-pro-preview-0912".into(),
        context_window: Some(500_000),
        ..Default::default()
    }];
    // Snapshot floor (no cache): extras append after the preset ids.
    let models = route_models(&deepseek, &RemoteCatalogCache::default(), declarations());
    assert_eq!(models.first().map(String::as_str), Some("deepseek-flash"));
    assert!(models.contains(&"deepseek-v4-pro-preview-0912".to_string()));

    // A catalog sync that omits the hidden id can never evict it —
    // the union happens after the sync, per connection.
    let mut cache = RemoteCatalogCache::default();
    cache.connection_models.insert(
        "ds-personal".to_string(),
        vec!["deepseek-v4-flash".to_string()],
    );
    assert_eq!(
        route_models(&deepseek, &cache, declarations()),
        vec![
            "deepseek-v4-flash".to_string(),
            "deepseek-v4-pro-preview-0912".to_string()
        ]
    );

    // Scoping: a second deepseek connection without extras derives nothing —
    // its snapshot floor is untouched and no extra id appears.
    let other = instance("ds-other", Some("deepseek"));
    assert_eq!(
        route_models(&other, &cache, declarations()),
        deepseek_seeds()
    );
    assert!(
        !route_models(&other, &cache, declarations())
            .contains(&"deepseek-v4-pro-preview-0912".to_string())
    );

    // A declared id the catalog list already carries is deduped, not doubled.
    let mut cache_hit = RemoteCatalogCache::default();
    cache_hit.connection_models.insert(
        "ds-personal".to_string(),
        vec![
            "deepseek-v4-flash".to_string(),
            "deepseek-v4-pro-preview-0912".to_string(),
        ],
    );
    assert_eq!(route_models(&deepseek, &cache_hit, declarations()).len(), 2);
}

#[test]
fn declared_extra_model_rides_the_preset_route_with_declared_capabilities() {
    let mut deepseek = instance("ds-personal", Some("deepseek"));
    deepseek.models.include = vec![nuo_persistence::connections::DeclaredModel {
        id: "deepseek-v4-pro-preview-0912".into(),
        context_window: Some(500_000),
        vision: Some(true),
        ..Default::default()
    }];
    let channel = derive_channel(
        &deepseek,
        "deepseek-v4-pro-preview-0912",
        &inputs_of(
            &RemoteCatalogCache::default(),
            &RouteSettingsStore::default(),
            &Credentials::default(),
        ),
    )
    .unwrap();
    // Routing falls through to the preset's derived route (DeepSeek Responses).
    match &channel.transport {
        Transport::OpenAiResponses {
            base_url, dialect, ..
        } => {
            assert_eq!(base_url, "https://api.deepseek.com/v1/responses");
            assert_eq!(*dialect, OpenAiResponsesDialect::PlaintextReasoning);
        }
        other => panic!("expected Responses transport, got {other:?}"),
    }
    // Declared capability facts overlay the registry default for an
    // unregistered id (user declaration is the remote layer).
    let capabilities = channel.capabilities();
    assert_eq!(capabilities.context_window, 500_000);
    assert_eq!(capabilities.vision, Some(true));
    // Undeclared fields fall through (no max_output_tokens declared).
    assert_eq!(capabilities.max_output_tokens, None);
}

#[test]
fn custom_instance_serves_its_declared_models() {
    let _sandbox = sandboxed_paths();
    register_mock_provider(
        "test-relay-declared",
        "https://relay.example.com/v1",
        WireProtocol::OpenAiChatCompletions,
        &[],
        nuo_protocol::CatalogShape::OpenAi,
    );
    let mut custom = instance("relay", Some("test-relay-declared"));
    custom.models.include = vec![
        nuo_protocol::model::DeclaredModel {
            id: "a".to_string(),
            ..Default::default()
        },
        nuo_protocol::model::DeclaredModel {
            id: "b".to_string(),
            ..Default::default()
        },
    ];
    assert_eq!(
        route_models(&custom, &RemoteCatalogCache::default(), declarations()),
        vec!["a", "b"]
    );
    let entry = derive_entries(
        &Connections {
            connections: vec![custom],
        },
        &inputs_of(
            &RemoteCatalogCache::default(),
            &RouteSettingsStore::default(),
            &Credentials::default(),
        ),
    )
    .pop()
    .expect("one entry");
    assert_eq!(entry.name, "relay");
    assert_eq!(entry.channels.len(), 2);
    assert!(matches!(
        entry.channels[0].transport,
        Transport::OpenAiChatCompletions { .. }
    ));
}

#[test]
fn adr0203_connection_pipe_valve_algebra() {
    use nuo_protocol::{ConnectionFilterPolicy, NamedFilterPolicy};
    let mut cache = RemoteCatalogCache::default();
    cache.connection_models.insert(
        "my-openai".to_string(),
        vec![
            "gpt-5.6-sol".to_string(),
            "gpt-5.6-luna".to_string(),
            "gpt-4o-mini".to_string(),
            "gpt-6-unannotated".to_string(),
        ],
    );

    // 1. Explicit safe filter ("baseline"): only models in baseline pass through.
    // gpt-6-unannotated is remote-discovered but NOT in baseline, so it is filtered out.
    let mut conn = instance("my-openai", Some("openai"));
    conn.models.filter = Some(ConnectionFilterPolicy::Named(NamedFilterPolicy::Baseline));
    let models = route_models(&conn, &cache, declarations());
    assert!(models.contains(&"gpt-5.6-sol".to_string()));
    assert!(models.contains(&"gpt-5.6-luna".to_string()));
    assert!(
        !models.contains(&"gpt-6-unannotated".to_string()),
        "baseline filter blocks unannotated astra"
    );

    // 2. Open filter ("all"): all remote models pass through pipe!
    conn.models.filter = Some(ConnectionFilterPolicy::Named(NamedFilterPolicy::All));
    let models = route_models(&conn, &cache, declarations());
    assert!(
        models.contains(&"gpt-6-unannotated".to_string()),
        "open filter admits remote astra"
    );

    // 3. Glob pattern filter: admits matching pattern only.
    conn.models.filter = Some(ConnectionFilterPolicy::Glob(vec!["gpt-5.6*".to_string()]));
    let models = route_models(&conn, &cache, declarations());
    assert!(models.contains(&"gpt-5.6-sol".to_string()));
    assert!(models.contains(&"gpt-5.6-luna".to_string()));
    assert!(!models.contains(&"gpt-4o-mini".to_string()));
    assert!(!models.contains(&"gpt-6-unannotated".to_string()));

    // 4. Sovereign injection (inject): bypasses filter unconditionally!
    conn.models.include = vec![nuo_persistence::connections::DeclaredModel {
        id: "gpt-6-unannotated".into(),
        context_window: Some(1_050_000),
        ..Default::default()
    }];
    let models = route_models(&conn, &cache, declarations());
    assert!(
        models.contains(&"gpt-6-unannotated".to_string()),
        "inject bypasses glob filter"
    );

    // 5. Absolute block: prunes model unconditionally!
    conn.models.exclude = vec!["gpt-5.6-luna".to_string()];
    let models = route_models(&conn, &cache, declarations());
    assert!(
        !models.contains(&"gpt-5.6-luna".to_string()),
        "block prunes unconditionally"
    );
}

#[test]
fn remote_catalog_provider_defaults_to_open_admission() {
    let mut cache = RemoteCatalogCache::default();
    cache.connection_models.insert(
        "relay".to_string(),
        vec!["nex-agi/nex-n2.5-pro:free".to_string()],
    );
    let connection = instance("relay", Some("openrouter"));

    assert_eq!(
        route_models(&connection, &cache, declarations()),
        vec!["nex-agi/nex-n2.5-pro:free"]
    );

    cache.connection_models.remove("relay");
    cache
        .model_lists
        .insert("relay".to_string(), ModelListCacheState::default());
    assert!(route_models(&connection, &cache, declarations()).is_empty());
}

#[test]
fn catalog_cache_identity_tracks_custom_headers() {
    let cache = RemoteCatalogCache::default();
    let mut connection = instance("relay", Some("openrouter"));
    let codex_identity = source_identity_for_connection(&connection, &cache).unwrap();

    connection
        .headers
        .insert("User-Agent".to_string(), "codex_cli_rs/future".to_string());
    connection.headers.insert(
        "openai-intent".to_string(),
        "conversation-edits".to_string(),
    );
    let future_identity = source_identity_for_connection(&connection, &cache).unwrap();

    assert_ne!(codex_identity, future_identity);
}

#[test]
fn deepseek_route_is_the_responses_transport() {
    let deepseek = instance("deepseek", Some("deepseek"));
    let channel = derive_channel(
        &deepseek,
        "deepseek-v4-flash",
        &inputs_of(
            &RemoteCatalogCache::default(),
            &RouteSettingsStore::default(),
            &Credentials::default(),
        ),
    )
    .unwrap();
    match &channel.transport {
        Transport::OpenAiResponses {
            base_url, dialect, ..
        } => {
            assert_eq!(base_url, "https://api.deepseek.com/v1/responses");
            assert_eq!(*dialect, OpenAiResponsesDialect::PlaintextReasoning);
        }
        other => panic!("expected Responses transport, got {other:?}"),
    }
}

#[test]
fn openai_route_uses_official_api_not_opencode_go_relay() {
    ensure_test_init();
    // OpenAI uses its official endpoint as its remote catalog source, and
    // its inference routes MUST target https://api.openai.com, never
    // the opencode.ai relay endpoint.
    let spec = crate::model_provider_spec("openai").expect("openai spec must exist");
    let protocol = spec.model_protocol("gpt-4o");
    let base_url = spec.endpoint(protocol).expect("openai endpoint");
    assert_eq!(protocol, WireProtocol::OpenAiChatCompletions);
    assert_eq!(base_url, "https://api.openai.com/v1/chat/completions");

    let openai_conn = instance("openai-main", Some("openai"));
    let channel = derive_channel(
        &openai_conn,
        "gpt-4o",
        &inputs_of(
            &RemoteCatalogCache::default(),
            &RouteSettingsStore::default(),
            &Credentials::default(),
        ),
    )
    .unwrap();
    match &channel.transport {
        Transport::OpenAiChatCompletions { base_url, .. } => {
            assert_eq!(base_url, "https://api.openai.com/v1/chat/completions");
        }
        other => panic!("expected OpenAi transport, got {other:?}"),
    }
}

#[test]
fn connection_uses_provider_transport_endpoint() {
    let relay_conn = instance("corp-relay", Some("openai"));
    let channel = derive_channel(
        &relay_conn,
        "gpt-4o",
        &inputs_of(
            &RemoteCatalogCache::default(),
            &RouteSettingsStore::default(),
            &Credentials::default(),
        ),
    )
    .unwrap();
    match &channel.transport {
        Transport::OpenAiChatCompletions { base_url, .. } => {
            assert_eq!(base_url, "https://api.openai.com/v1/chat/completions");
        }
        other => panic!("expected OpenAi transport, got {other:?}"),
    }
}

#[test]
fn preset_instance_always_uses_the_hardcoded_template_endpoint() {
    let deepseek = instance("deepseek", Some("deepseek"));
    let channel = derive_channel(
        &deepseek,
        "deepseek-v4-flash",
        &inputs_of(
            &RemoteCatalogCache::default(),
            &RouteSettingsStore::default(),
            &Credentials::default(),
        ),
    )
    .unwrap();
    match &channel.transport {
        Transport::OpenAiResponses { base_url, .. } => {
            assert_eq!(base_url, "https://api.deepseek.com/v1/responses");
        }
        other => panic!("expected Responses transport, got {other:?}"),
    }
}

#[test]
fn credential_resolves_env_then_credentials_then_empty() {
    let _guard = ENV_GUARD.lock().unwrap_or_else(|e| e.into_inner());
    let _sandbox = sandboxed_paths();
    let mut creds = Credentials::default();
    creds.set_api_key("deepseek", Some("from-file".into()));
    creds.save().unwrap();

    // No env → the stored credential.
    unsafe {
        std::env::remove_var("DEEPSEEK_API_KEY");
    }
    let deepseek = instance("deepseek", Some("deepseek"));
    assert_eq!(
        resolve_credential(&deepseek, &creds).expose_secret(),
        "from-file"
    );

    // `api_key_env` set and populated → env wins.
    let mut env_instance = instance("deepseek", Some("deepseek"));
    env_instance.api_key_env = Some("DEEPSEEK_API_KEY".to_string());
    unsafe {
        std::env::set_var("DEEPSEEK_API_KEY", "from-env");
    }
    assert_eq!(
        resolve_credential(&env_instance, &creds).expose_secret(),
        "from-env"
    );

    // The surface's own declaration is the last resort: a connection with no
    // stored key still resolves the variable its package names.
    let stored = Credentials::default();
    let declared = instance("declared-env", Some("deepseek"));
    assert_eq!(
        resolve_credential(&declared, &stored).expose_secret(),
        "from-env",
        "the package's declared env var is read even when the connection names none"
    );

    // No credential anywhere → empty (a keyless relay sends no bearer). This is a
    // declared relay with no env var of its own.
    unsafe {
        std::env::remove_var("DEEPSEEK_API_KEY");
    }
    let bare = instance("relay", Some("my-keyless-relay"));
    assert!(
        resolve_credential(&bare, &stored)
            .expose_secret()
            .is_empty(),
        "a surface that declares no key source and has no stored key sends nothing"
    );
}

#[test]
fn reasoning_route_settings_apply_to_anthropic_routes() {
    let cache = RemoteCatalogCache::default();
    let mut routes = RouteSettingsStore::default();
    routes
        .settings_for_mut("anthropic", "claude-opus-4-8")
        .tunings
        .set_effort(Some(Effort::Max));
    routes
        .settings_for_mut("anthropic", "claude-opus-4-8")
        .tunings
        .set_thinking(Some(false));

    let anthropic = instance("anthropic", Some("anthropic"));
    let channel = derive_channel(
        &anthropic,
        "claude-opus-4-8",
        &inputs_of(&cache, &routes, &Credentials::default()),
    )
    .unwrap();
    // Depth and the switch live on the channel's tunings, not on the
    // transport: the transport is the pipe, the tuning is the user's choice
    //.
    assert!(matches!(
        channel.transport,
        Transport::AnthropicMessages { .. }
    ));
    assert_eq!(
        channel.tunings.effort(),
        Some(Effort::Max),
        "the stored depth reaches the channel"
    );
    assert_eq!(channel.tunings.thinking(), Some(false), "explicit off wins");
    // A sibling model with no entry stays at the opt-in default (off).
    let sonnet = derive_channel(
        &anthropic,
        "claude-sonnet-4-6",
        &inputs_of(&cache, &routes, &Credentials::default()),
    )
    .unwrap();
    assert!(matches!(
        sonnet.transport,
        Transport::AnthropicMessages { .. }
    ));
    assert_eq!(
        sonnet.effective_effort(&sonnet.capabilities()),
        Some(Effort::Medium),
        "a sibling with no stored choice takes the framework's neutral \
         default depth — the midpoint, snapped up onto the route's ladder \
; deeper is an explicit choice, not an inherited one"
    );
    assert_eq!(
        sonnet.thinking_state(&sonnet.capabilities()),
        Some(false),
        "the thinking switch has no user choice, so it is off"
    );
    assert!(sonnet.tunings.thinking().is_none(), "nothing was stored");
}

#[test]
fn model_level_protocol_cascade_resolution() {
    let _sandbox = sandboxed_paths();
    let mut cache = RemoteCatalogCache::default();
    // Advertise that a model on an OpenAI-compatible connection wants Anthropic wire format
    cache.remote_metadata.insert("corp-relay".to_string(), {
        let mut m = std::collections::BTreeMap::new();
        m.insert(
            "claude-custom".to_string(),
            nuo_protocol::RemoteModelMetadata {
                protocol: Some(WireProtocol::AnthropicMessages),
                ..Default::default()
            },
        );
        m
    });
    register_mock_provider(
        "corp-relay-test-prov",
        "https://relay.example.com/v1",
        WireProtocol::OpenAiChatCompletions,
        &[],
        nuo_protocol::CatalogShape::OpenAi,
    );
    let conn = Connection {
        name: "corp-relay".to_string(),
        provider: "corp-relay-test-prov".to_string(),
        ..Default::default()
    };
    let channel = derive_channel(
        &conn,
        "claude-custom",
        &inputs_of(
            &cache,
            &RouteSettingsStore::default(),
            &Credentials::default(),
        ),
    )
    .unwrap();
    assert!(
        matches!(
            &channel.transport,
            Transport::AnthropicMessages {
                dialect: crate::catalog::AnthropicMessagesDialect::Standard,
                ..
            }
        ),
        "model-level protocol override is honored over provider default"
    );
}

#[test]
fn seedless_gateway_negotiates_only_advertised_protocols() {
    use crate::adapters::catalog::{CatalogShape, parser_for};
    let conn = instance("relay", Some("commandcode-goat"));
    let mut cache = RemoteCatalogCache::default();
    assert!(route_models(&conn, &cache, declarations()).is_empty());
    let models = parser_for(CatalogShape::OpenAi).parse_json(&serde_json::json!({"data":[
        {"id":"deepseek/deepseek-v4-pro","context_length":123456,"supports_image_in":true,
            "supported_endpoints":["/chat/completions","/responses","/messages"]},
        {"id":"claude-sonnet-5-5","supported_endpoints":["/messages"]},
        {"id":"deepseek/deepseek-v4-flash-fast","supported_endpoints":["/chat/completions"]},
        {"id":"unknown-model","supported_endpoints":["/systemone"]}
    ]}));
    cache.remote_metadata.insert(
        conn.name.clone(),
        models
            .iter()
            .map(|m| (m.id.clone(), m.remote_metadata()))
            .collect(),
    );
    let inputs = inputs_with_cache(&cache);
    let channel = derive_channel(&conn, &models[0].id, &inputs).unwrap();
    assert_eq!(channel.model, models[0].id);
    assert!(matches!(
        channel.transport,
        Transport::OpenAiResponses {
            dialect: OpenAiResponsesDialect::Standard,
            ..
        }
    ));
    let metadata = channel.remote.unwrap();
    assert_eq!(metadata.context_window, Some(123456));
    assert_eq!(metadata.max_output_tokens, Some(65536));
    assert_eq!(metadata.vision, Some(true));
    assert_eq!(metadata.family.as_deref(), Some("deepseek"));
    assert_eq!(models[0].max_output_tokens, None);
    // A Chat-default relay must honor a matched base's Responses preference
    // only while Responses is actually advertised.
    let chat_relay = instance("relay", Some("openrouter"));
    assert!(matches!(
        derive_channel(&chat_relay, &models[0].id, &inputs)
            .unwrap()
            .transport,
        Transport::OpenAiResponses { .. }
    ));
    let row = cache
        .remote_metadata
        .get_mut(&conn.name)
        .unwrap()
        .get_mut(&models[0].id)
        .unwrap();
    row.supported_protocols = Some(vec![WireProtocol::OpenAiChatCompletions]);
    row.tool_call = Some(false);
    let restricted = derive_channel(&conn, &models[0].id, &inputs_with_cache(&cache)).unwrap();
    assert!(matches!(
        restricted.transport,
        Transport::OpenAiChatCompletions { .. }
    ));
    assert_eq!(restricted.remote.unwrap().tool_call, Some(false));
    assert!(matches!(
        derive_channel(&conn, &models[1].id, &inputs)
            .unwrap()
            .transport,
        Transport::AnthropicMessages { .. }
    ));
    let fast = derive_channel(&conn, &models[2].id, &inputs).unwrap();
    assert!(matches!(
        fast.transport,
        Transport::OpenAiChatCompletions { .. }
    ));
    assert_eq!(fast.capabilities().vision, None);
    assert!(fast.capabilities().accepts_images());
    assert_eq!(fast.remote.unwrap().max_output_tokens, None);
    assert!(derive_channel(&conn, &models[3].id, &inputs).is_err());
    let mut ids_only = RemoteCatalogCache::default();
    ids_only
        .remote_metadata
        .entry(conn.name.clone())
        .or_default()
        .insert(models[0].id.clone(), Default::default());
    let inherited = derive_channel(&conn, &models[0].id, &inputs_with_cache(&ids_only)).unwrap();
    assert_eq!(inherited.capabilities().vision, Some(false));
    let mut forced = conn.clone();
    forced
        .models
        .overrides
        .entry(models[2].id.clone())
        .or_default()
        .protocol = Some(WireProtocol::OpenAiResponses);
    assert!(derive_channel(&forced, &models[2].id, &inputs).is_err());
}
