//! Tests for the provider composition root: spec uniqueness, route
//! derivation, factory dispatch, and typed quota-port resolution.

use nuo_model_routing::catalog::Transport;
use std::borrow::Cow;

use super::*;
use nuo_model_routing::{HeaderList, ModelIdList, ModelProtocolList};
use nuo_protocol::RemoteCatalogSource;

fn fixture_specs() -> Vec<std::sync::Arc<ModelProviderSpec>> {
    crate::composition::provider_registry::init();
    nuo_model_routing::provider_catalog_specs()
}

#[test]
fn chat_credentials_recheck_revocation_and_installed_revision() {
    use nuo_plugin_host::provider_plugins::{
        ProviderPluginRegistry, approve_provider_plugin, deny_provider_plugin,
    };
    use nuo_protocol::{ProviderError, RetryDisposition, static_credential};

    // Legacy provider aliases select the same installed package. They must
    // not get the unrestricted source used for a user-declared endpoint.
    init();
    let source = static_credential("test-key");
    for alias in ["google", "gemini"] {
        let guarded = chat::bind(alias, source.clone());
        assert!(!Arc::ptr_eq(&source, &guarded));
    }
    assert!(Arc::ptr_eq(
        &source,
        &chat::bind("uninstalled-example", source.clone())
    ));

    let tmp = tempfile::tempdir().unwrap();
    let db = nuo_persistence::db::PersistenceHandle::spawn(tmp.path().join("trust.db"), None);
    let package = tmp.path().join("studio-chat");
    std::fs::create_dir(&package).unwrap();
    let load = |revision| {
        std::fs::write(
            package.join("provider.toml"),
            format!("schema_version=1\nid='studio-chat'\nname='Studio Chat'\nroot_url='https://chat.example/v{revision}'\n"),
        )
        .unwrap();
        ProviderPluginRegistry::load_from_dir(tmp.path())
    };
    let initial = load(1);
    let plugin = &initial.plugins["studio-chat"];
    let spec = nuo_model_routing::model_provider_spec_from_manifest(&plugin.manifest).unwrap();
    let capture =
        |registry| chat::ChatCredentials::capture(&spec, registry, static_credential("test-key"));
    let pinned = capture(&initial);
    pinned.authorize(&db, &initial).unwrap();
    deny_provider_plugin(&db, plugin).unwrap();
    let refusal = pinned.authorize(&db, &initial).unwrap_err();
    assert_eq!(refusal, "provider plugin revoked");
    assert_eq!(
        ProviderError::authentication("echo-demo", refusal).retry_disposition(),
        RetryDisposition::Never
    );
    approve_provider_plugin(&db, plugin, 100).unwrap();
    pinned.authorize(&db, &initial).unwrap();
    let next = load(2);
    assert!(pinned.authorize(&db, &next).is_err());
    assert!(capture(&next).authorize(&db, &next).is_err());
    assert!(
        pinned
            .authorize(&db, &ProviderPluginRegistry::default())
            .is_err()
    );
}

#[test]
fn installed_provider_specs_have_unique_nonempty_ids_and_resolve() {
    let specs = fixture_specs();
    assert!(!specs.is_empty(), "fixture catalog must expose specs");
    let mut ids: Vec<&str> = specs.iter().map(|spec| spec.id.as_ref()).collect();
    ids.sort_unstable();
    assert!(ids.iter().all(|id| !id.is_empty()));
    let dups: Vec<&[&str]> = ids.windows(2).filter(|pair| pair[0] == pair[1]).collect();
    assert!(dups.is_empty(), "duplicate provider ids: {dups:?}");
    for spec in specs {
        let resolved = model_provider_spec(&spec.id).expect("id resolves");
        assert_eq!(resolved.id, spec.id);
        assert!(spec.validate().is_ok(), "{}: invalid spec", spec.id);
    }
    assert!(model_provider_spec("does-not-exist").is_none());
}

#[test]
fn user_declared_provider_can_be_registered_and_resolved() {
    let test_id = "test-corp-relay";
    let custom_spec = ModelProviderSpec {
        dialect: nuo_protocol::ProviderDialect::Standard,
        protocol_roots: Cow::Borrowed(&[]),
        catalog_root_url: None,
        prompt_cache: nuo_protocol::surface::ProviderPromptCache::default(),
        id: Cow::Borrowed(test_id),
        label: Cow::Borrowed("Test Corp Relay"),
        description: None,
        auth: nuo_protocol::ConnectionAuth::Static,
        default_login_method: None,
        api_key_env: None,
        shared_profiles: None,
        baselines: Cow::Borrowed(&[]),
        root_url: Cow::Borrowed("https://relay.example.com/v1"),
        user_agent: None,
        protocol: nuo_protocol::inference::WireProtocol::OpenAiChatCompletions,
        model_protocols: ModelProtocolList::EMPTY,
        models: ModelIdList::EMPTY,
        catalog_source: RemoteCatalogSource::None,
        default_headers: HeaderList::EMPTY,
        session_headers: HeaderList::EMPTY,
        realm_headers: HeaderList::EMPTY,
        quota: None,
        display_policy: nuo_model_routing::DisplayPolicy::Native,
        responses_state: nuo_protocol::ResponsesState::Stateless,
        retry_profile: nuo_protocol::RetryProfile::Standard,
        transport: nuo_protocol::ProviderTransportSpec::STANDARD,
    };
    register_user_declared_provider(custom_spec).unwrap();
    let resolved = model_provider_spec(test_id).expect("dynamic spec resolves");
    assert_eq!(resolved.id, test_id);
    assert_eq!(resolved.root_url, "https://relay.example.com/v1");
}

#[test]
fn user_declared_provider_uses_the_shared_registry() {
    // The server kept its own user-declared table, empty after a restart, so
    // Add/EditConnection rejected a provider the catalog still resolved. There
    // is now one table: registering through the server helper is immediately
    // visible to the substrate, and the server lookup reads it back.
    let id = "test-shared-registry-relay";
    register_user_declared_provider(ModelProviderSpec {
        id: Cow::Borrowed(id),
        label: Cow::Borrowed("Shared Registry Relay"),
        description: None,
        auth: nuo_protocol::ConnectionAuth::Static,
        default_login_method: None,
        api_key_env: None,
        root_url: Cow::Borrowed("https://shared.example.com/v1"),
        protocol_roots: Cow::Borrowed(&[]),
        catalog_root_url: None,
        prompt_cache: nuo_protocol::surface::ProviderPromptCache::default(),
        user_agent: None,
        shared_profiles: None,
        baselines: Cow::Borrowed(&[]),
        protocol: nuo_protocol::inference::WireProtocol::OpenAiChatCompletions,
        model_protocols: ModelProtocolList::EMPTY,
        dialect: nuo_protocol::ProviderDialect::Standard,
        models: ModelIdList::EMPTY,
        catalog_source: RemoteCatalogSource::None,
        default_headers: HeaderList::EMPTY,
        session_headers: HeaderList::EMPTY,
        realm_headers: HeaderList::EMPTY,
        quota: None,
        display_policy: nuo_model_routing::DisplayPolicy::Native,
        responses_state: nuo_protocol::ResponsesState::Stateless,
        retry_profile: nuo_protocol::RetryProfile::Standard,
        transport: nuo_protocol::ProviderTransportSpec::STANDARD,
    })
    .unwrap();

    assert!(
        nuo_model_routing::user_declared_provider_spec(id).is_some(),
        "the substrate registry must hold the provider",
    );
    assert_eq!(
        model_provider_spec(id).unwrap().root_url,
        "https://shared.example.com/v1",
        "the server lookup must read the same registry",
    );
}

#[test]
fn shared_baseline_ids_are_identical_across_provider_tables() {
    use std::collections::HashMap;

    fn signature(m: &nuo_protocol::Model) -> String {
        format!(
            "{}|{:?}|{:?}|{}|{:?}|{:?}|{:?}",
            m.family,
            m.context_window,
            m.thinking,
            m.tool_call,
            m.vision,
            m.effort_levels,
            m.wire_entities.map(|wf| wf.entities.len()),
        )
    }

    let mut seen: HashMap<&str, (String, String)> = HashMap::new();
    for spec in fixture_specs() {
        for m in spec.baselines.iter() {
            let sig = signature(m);
            let provider = spec.id.to_string();
            if let Some((first_provider, first_sig)) = seen.insert(m.id, (provider.clone(), sig)) {
                assert_eq!(
                    first_sig,
                    seen[m.id].1,
                    "{id}: baseline declared by {first_provider} and {provider} disagree \
                     (context_window/thinking/tool_call/vision/format/effort)",
                    id = m.id
                );
            }
        }
    }
}

#[test]
fn endpoint_for_applies_root_algebra_per_protocol() {
    use nuo_protocol::inference::WireProtocol;
    use nuo_protocol::{ApiRoot, ProviderDialect};

    let root = ApiRoot::parse("https://opencode.ai/inference/anthropic/v1").unwrap();
    assert_eq!(
        endpoint_for(
            ProviderDialect::Standard,
            &root,
            WireProtocol::AnthropicMessages
        ),
        "https://opencode.ai/inference/anthropic/v1/messages"
    );
    let google_root = ApiRoot::parse("https://opencode.ai/inference/google/v1beta").unwrap();
    assert_eq!(
        endpoint_for(
            ProviderDialect::Standard,
            &google_root,
            WireProtocol::GoogleGenerateContent
        ),
        "https://opencode.ai/inference/google/v1beta"
    );
}

// ── Typed quota port (`[INV-PROV-08]`) ──────────────────────────────────────

/// A surface that advertises quota must be able to answer it: the port names a
/// plugin, and that plugin must declare the `fetch_usage` hook. Either half alone
/// is satisfiable while the feature is broken — a spec with a port and no hook
/// advertises usage it can never fetch, and a hook nobody routes to is dead code.
#[test]
fn a_quota_port_always_names_a_plugin_with_the_usage_hook() {
    crate::composition::provider_registry::init();
    let mut count = 0;
    for manifest in crate::test_support::manifests("tests/fixtures") {
        let spec = model_provider_spec(&manifest.id).expect("registered provider");
        let hook = manifest.has_wasm_hook(nuo_protocol::ProviderWasmHook::FetchUsage);
        assert_eq!(spec.quota.is_some(), hook, "{}", manifest.id);
        if let Some(QuotaPort::Plugin(id)) = &spec.quota {
            assert_eq!(id, &manifest.id);
            count += 1;
        }
    }
    assert!(count > 0);
}

#[test]
fn build_provider_stamps_entry_id_on_openai_compat() {
    let channel = Channel {
        id: "default".to_string(),
        transport: Transport::OpenAiChatCompletions {
            base_url: "https://api.openai.com/v1/chat/completions".to_string(),
            dialect: Default::default(),
            user_agent: "agent".to_string(),
            headers: Vec::new(),
        },
        credentials: nuo_protocol::static_credential("k"),
        model: "gpt-4o".to_string(),
        remote: None,
        user_overrides: None,
        tunings: Default::default(),
        prompt_cache_preference: nuo_protocol::PromptCachePreference::default(),
        session_headers: Vec::new(),
        realm_headers: Vec::new(),
        retry_profile: nuo_protocol::RetryProfile::Standard,
        prompt_cache: nuo_protocol::PromptCacheCapabilities::unsupported(),
    };
    let provider = build_provider_for_channel(&channel, "openai", "openai", None);
    assert_eq!(provider.provider_id(), "openai");
    assert_eq!(provider.model(), "gpt-4o");
}

#[test]
fn openai_channel_without_override_defaults_effort_on_the_wire() {
    // The GLM surface is a package, so its baseline (and the default depth that
    // follows from it) only exists once the shipped set is installed.
    crate::composition::provider_registry::init();
    let channel = Channel {
        id: "default".to_string(),
        transport: Transport::OpenAiChatCompletions {
            base_url: "https://open.bigmodel.cn/api/coding/paas/v4/chat/completions".to_string(),
            dialect: Default::default(),
            user_agent: "agent".to_string(),
            headers: Vec::new(),
        },
        credentials: nuo_protocol::static_credential("k"),
        model: "glm-5.3".to_string(),
        remote: None,
        user_overrides: None,
        tunings: Default::default(),
        prompt_cache_preference: nuo_protocol::PromptCachePreference::default(),
        session_headers: Vec::new(),
        realm_headers: Vec::new(),
        retry_profile: nuo_protocol::RetryProfile::Standard,
        prompt_cache: nuo_protocol::PromptCacheCapabilities::unsupported(),
    };
    let provider =
        build_provider_for_channel(&channel, "glm-coding-plan-cn", "glm-coding-plan-cn", None);
    assert_eq!(provider.effort(), Some(nuo_protocol::Effort::High));

    // A user choice is a tuning on the channel, so overriding it must take
    // effect without touching the transport at all.
    let mut pinned = channel;
    pinned.tunings.set_effort(Some(nuo_protocol::Effort::Low));
    let provider =
        build_provider_for_channel(&pinned, "glm-coding-plan-cn", "glm-coding-plan-cn", None);
    assert_eq!(provider.effort(), Some(nuo_protocol::Effort::Low));
}

#[test]
fn ladderless_model_keeps_absent_effort_on_the_wire() {
    let channel = Channel {
        id: "default".to_string(),
        transport: Transport::OpenAiChatCompletions {
            base_url: "https://api.openai.com/v1/chat/completions".to_string(),
            dialect: Default::default(),
            user_agent: "agent".to_string(),
            headers: Vec::new(),
        },
        credentials: nuo_protocol::static_credential("k"),
        model: "gpt-4o".to_string(),
        remote: None,
        user_overrides: None,
        tunings: Default::default(),
        prompt_cache_preference: nuo_protocol::PromptCachePreference::default(),
        session_headers: Vec::new(),
        realm_headers: Vec::new(),
        retry_profile: nuo_protocol::RetryProfile::Standard,
        prompt_cache: nuo_protocol::PromptCacheCapabilities::unsupported(),
    };
    let provider = build_provider_for_channel(&channel, "openai", "openai", None);
    assert_eq!(provider.effort(), None);
}

#[test]
fn build_provider_dispatches_anthropic_transport() {
    let channel = Channel {
        id: "qwen3.6-plus".to_string(),
        transport: Transport::AnthropicMessages {
            base_url: "https://opencode.ai/inference/anthropic/v1/messages".to_string(),
            dialect: Default::default(),
            user_agent: "agent".to_string(),
            headers: Vec::new(),
        },
        credentials: nuo_protocol::static_credential("go-key"),
        model: "qwen3.6-plus".to_string(),
        remote: None,
        user_overrides: None,
        tunings: Default::default(),
        prompt_cache_preference: nuo_protocol::PromptCachePreference::default(),
        session_headers: Vec::new(),
        realm_headers: Vec::new(),
        retry_profile: nuo_protocol::RetryProfile::Standard,
        prompt_cache: nuo_protocol::PromptCacheCapabilities::unsupported(),
    };
    let provider = build_provider_for_channel(&channel, "opencode-go", "opencode-go", None);
    assert_eq!(provider.provider_id(), "opencode-go");
    assert_eq!(provider.model(), "qwen3.6-plus");
}

#[test]
fn build_provider_dispatches_google_interactions_transport() {
    let channel = Channel {
        id: "gemini-3.8-flash".to_string(),
        transport: Transport::GoogleInteractions {
            base_url: "https://generativelanguage.googleapis.com/v1beta".to_string(),
            dialect: Default::default(),
            user_agent: nuo_model_wire::NUO_USER_AGENT.to_string(),
            headers: Vec::new(),
        },
        credentials: nuo_protocol::static_credential("goog-key"),
        model: "gemini-3.8-flash".to_string(),
        remote: None,
        user_overrides: None,
        tunings: Default::default(),
        prompt_cache_preference: nuo_protocol::PromptCachePreference::default(),
        session_headers: Vec::new(),
        realm_headers: Vec::new(),
        retry_profile: nuo_protocol::RetryProfile::Standard,
        prompt_cache: nuo_protocol::PromptCacheCapabilities::unsupported(),
    };
    let provider = build_provider_for_channel(&channel, "google", "google", None);
    assert_eq!(provider.provider_id(), "google");
    assert_eq!(provider.model(), "gemini-3.8-flash");
    assert_eq!(
        provider.wire_protocol(),
        Some(nuo_protocol::inference::WireProtocol::GoogleInteractions)
    );
}

#[test]
fn fixture_provider_models_resolve_with_expected_wire_formats() {
    use nuo_protocol::inference::WireProtocol;
    // Both surfaces are packages now, so their baselines exist only once the
    // shipped set is installed.
    crate::composition::provider_registry::init();
    let cases: &[(&str, &[&str], WireProtocol)] = &[
        (
            "anthropic",
            nuo_protocol::model_providers::ANTHROPIC_BUILTIN_MODELS,
            WireProtocol::AnthropicMessages,
        ),
        (
            "google",
            nuo_protocol::model_providers::GOOGLE_BUILTIN_MODELS,
            WireProtocol::GoogleGenerateContent,
        ),
    ];
    for (provider_id, ids, expected) in cases {
        let spec = model_provider_spec(provider_id).expect("provider resolves");
        for id in ids.iter() {
            let model = nuo_protocol::model::resolve(id);
            assert_eq!(model.id, *id, "model {id} must be registered");
            assert_eq!(
                spec.model_protocol(id),
                *expected,
                "{provider_id}/{id} wire format"
            );
        }
    }
}

// ── OAuth provider registration (`[INV-PROV-07]`) ─────────────────

#[test]
fn init_registers_every_vendor_oauth_surface() {
    // The auth engine (`nuo_model_routing::auth`) links no vendor; the composition root must
    // register every surface exactly once so `oauth_provider(id)` resolves.
    init();
    // Only surfaces this binary links. Every other OAuth surface is a Provider
    // Plugin's `[auth.oauth]` declaration and is registered by
    // `provider_plugins::init_provider_plugins` when that package is installed,
    // so asserting its presence here would assert a package, not the binary.
    assert!(
        nuo_model_routing::auth::oauth_provider("xai").is_some(),
        "the xAI OAuth surface must be registered by init()"
    );
}

/// Response statefulness survives the last hop: a surface that declares no
/// storage is built into a provider that replays in full and never anchors a
/// turn on `previous_response_id`.
///
/// CommandCode's `/provider/v1` accepts `store: true` and answers with a
/// response id, so "the endpoint took `store`" is not evidence of storage. A
/// delta-only follow-up turn then arrived upstream as a lone `tool` message and
/// was rejected with `400 Messages with role 'tool' must be a response to a
/// preceding message with 'tool_calls'`.
#[test]
fn unstated_responses_storage_replays_the_full_context() {
    let channel = |state: nuo_protocol::ResponsesState,
                   dialect: nuo_protocol::OpenAiResponsesDialect| Channel {
        id: "default".into(),
        transport: Transport::OpenAiResponses {
            base_url: "https://relay.example.com/v1/responses".into(),
            dialect,
            state,
            user_agent: "ua".into(),
            headers: Vec::new(),
        },
        credentials: nuo_protocol::static_credential("k"),
        model: "deepseek/deepseek-v4.1-flash".into(),
        remote: None,
        user_overrides: None,
        tunings: Default::default(),
        prompt_cache: nuo_protocol::PromptCacheCapabilities::unsupported(),
        prompt_cache_preference: nuo_protocol::PromptCachePreference::default(),
        session_headers: Vec::new(),
        realm_headers: Vec::new(),
        retry_profile: nuo_protocol::RetryProfile::Standard,
    };

    let stateless = build_provider_for_channel(
        &channel(
            nuo_protocol::ResponsesState::Stateless,
            nuo_protocol::OpenAiResponsesDialect::Standard,
        ),
        "commandcode-goat",
        "commandcode-goat",
        None,
    );
    assert_eq!(
        stateless.continuation_mode(),
        nuo_protocol::ContinuationMode::OpaqueReplay,
        "an OpenAI-shaped surface that declares no storage must not take a remote cursor"
    );

    let stored = build_provider_for_channel(
        &channel(
            nuo_protocol::ResponsesState::Stored,
            nuo_protocol::OpenAiResponsesDialect::Standard,
        ),
        "openai",
        "openai",
        None,
    );
    assert_eq!(
        stored.continuation_mode(),
        nuo_protocol::ContinuationMode::RemoteStored,
        "a surface that declares storage may anchor turns on a response id"
    );

    let dialect_without_store = build_provider_for_channel(
        &channel(
            nuo_protocol::ResponsesState::Stored,
            nuo_protocol::OpenAiResponsesDialect::PlaintextReasoning,
        ),
        "deepseek-api",
        "deepseek",
        None,
    );
    assert_eq!(
        dialect_without_store.continuation_mode(),
        nuo_protocol::ContinuationMode::OpaqueReplay,
        "a dialect whose schema has no `store` keeps replay even when the surface declares storage"
    );
}
