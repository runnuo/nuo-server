//! Installing and uninstalling manifests replaces process-wide registries.
//! Run these public-API checks in a separate process from route selection.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use nuo_model_routing::spec::*;
use nuo_protocol::{ConnectionAuth, ProviderPluginManifest};
use std::borrow::Cow;

fn plugin(id: &str) -> ProviderPluginManifest {
    let manifest = format!(
        r#"
        schema_version = 1
        id = "{id}"
        name = "Declared {id}"
        root_url = "https://{id}.example.com/v1"
        default_protocol = "openai-chat-completions"
        models = ["declared-heavy", "declared-light"]

        [[baselines]]
        id = "declared-heavy"
        family = "declared"
        context_window = 1_000_000
        reasoning = "adaptive_always_on"
        tool_call = true
        vision = true
        effort_levels = ["low", "high"]

        [[baselines]]
        id = "declared-light"
        context_window = 32_768
        vision = false
        "#,
    );
    toml::from_str(&manifest).expect("manifest parses")
}

#[test]
fn provider_catalog_excludes_user_declared_endpoints() {
    let id = "user-catalog-fixture";
    let mut spec = model_provider_spec_from_manifest(&plugin(id)).expect("plugin spec");
    spec.id = Cow::Borrowed(id);
    spec.label = Cow::Borrowed("User Catalog Fixture");
    spec.description = None;
    spec.auth = ConnectionAuth::Static;
    spec.default_login_method = None;
    register_user_declared_provider(spec).expect("register user provider");
    assert!(
        provider_catalog_specs().iter().all(|spec| spec.id != id),
        "user-declared endpoints are not curated package templates"
    );
    assert!(
        model_provider_spec(id).is_some(),
        "the same declaration still resolves for routing"
    );
}

/// A surface declaring a model must be able to say what it can do: its rows
/// reach `resolve`, which is what every request-time capability read
/// consults. Dropped on the floor, every consumer would guess.
#[test]
fn a_declared_baseline_resolves_at_request_time() {
    let base_plugins = crate::test_manifests();
    let id = "declared-surface";
    let mut with_declared = base_plugins.clone();
    with_declared.push(plugin(id));
    sync_provider_plugin_specs(&with_declared).expect("sync");

    let heavy = nuo_protocol::model::resolve("declared-heavy");
    assert_eq!(heavy.id, "declared-heavy");
    assert_eq!(heavy.family, "declared");
    assert_eq!(heavy.context_window, 1_000_000);
    assert_eq!(
        heavy.thinking,
        nuo_protocol::reasoning::ReasoningSupport::AdaptiveAlwaysOn,
        "the declared encoding survives: a boolean could not say that this \
         model's thinking cannot be switched off"
    );
    assert!(
        heavy.thinking.chain_disclosed(),
        "an always-on encoding still discloses its chain"
    );
    // The distinction a boolean erased: `adaptive_always_on` is not a plain
    // "has reasoning" flag — the transport must refuse to turn it off.
    assert_ne!(
        heavy.thinking,
        nuo_protocol::reasoning::ReasoningSupport::ReasoningContent
    );
    assert!(heavy.tool_call);
    assert_eq!(heavy.vision, Some(true));
    assert_eq!(
        heavy.effort_levels,
        &[nuo_protocol::Effort::Low, nuo_protocol::Effort::High],
        "the declared ladder survives as typed depths"
    );

    let light = nuo_protocol::model::resolve("declared-light");
    assert_eq!(light.family, id, "family defaults to the surface id");
    assert!(!light.thinking.reasons());
    assert_eq!(light.vision, Some(false));
    assert!(light.tool_call, "tool calling stays on unless refused");

    let spec = model_provider_spec(id).expect("spec resolves");
    assert_eq!(spec.baselines.len(), 2);

    // Uninstalling the package stops its models resolving: a ghost baseline
    // would let a removed surface keep answering capability queries.
    sync_provider_plugin_specs(&base_plugins).expect("sync base");
    assert!(
        !nuo_protocol::model::resolve("declared-heavy")
            .family
            .eq("declared"),
        "a removed declaration stops resolving"
    );
}
#[cfg(test)]
fn test_manifests() -> Vec<nuo_protocol::ProviderPluginManifest> {
    [
        include_str!("../../testdata/anthropic.toml"),
        include_str!("../../testdata/openai.toml"),
    ]
    .into_iter()
    .map(|raw| toml::from_str(raw).expect("valid test manifest"))
    .collect()
}
