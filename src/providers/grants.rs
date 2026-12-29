//! Declarative generation and streaming grants share destination checks.
//! Separate private files prevent one permission from authorizing the other.
use nuo_host::secure_file;
use nuo_plugin_host::provider_plugins::ProviderPluginRegistry;
use nuo_protocol::ResolvedProviderPlugin;
use serde::Deserialize;
use std::path::Path;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Policy {
    grants: Vec<Grant>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Grant {
    provider: String,
    endpoint: String,
}

pub(crate) fn media(config: &Path, provider: &str) -> Option<ResolvedProviderPlugin> {
    resolve(config, provider, "media.toml")
}

pub(crate) fn voice(config: &Path, provider: &str) -> Option<ResolvedProviderPlugin> {
    resolve(config, provider, "voice.toml")
}

pub(crate) fn computer(config: &Path, provider: &str) -> Option<ResolvedProviderPlugin> {
    resolve(config, provider, "computer.toml")
}

fn resolve(config: &Path, provider: &str, policy: &str) -> Option<ResolvedProviderPlugin> {
    if !nuo_protocol::is_valid_provider_id(provider) {
        return None;
    }
    let bytes = secure_file::read_private(&config.join(policy)).ok()?;
    let policy: Policy = toml::from_str(std::str::from_utf8(&bytes).ok()?).ok()?;
    let mut grants = policy.grants.into_iter().filter(|g| g.provider == provider);
    let grant = grants.next()?;
    if grants.next().is_some()
        || !nuo_persistence::config::valid_provider_endpoint(&grant.endpoint)
        || grant.endpoint.ends_with('/')
    {
        return None;
    }
    let dir = config.join("providers");
    let package = dir.join(provider);
    if dir.is_symlink() || package.is_symlink() || package.join("provider.toml").is_symlink() {
        return None;
    }
    let plugin = ProviderPluginRegistry::load_one_from_dir(&dir, provider)?;
    if plugin.requires_admission() || plugin.manifest.root_url != grant.endpoint {
        return None;
    }
    Some(plugin)
}
