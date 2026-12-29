//! Provider static specifications, route resolutions, and prompt-cache policies.

use nuo_protocol::dialects::{
    ProviderDialect, ResponsesState, clean_model_display_name, format_model_display_name,
};
use nuo_protocol::inference::WireProtocol;
use nuo_protocol::model::Model;
use nuo_protocol::model_providers::{UserDeclaredProvider, canonical_provider_id};
use nuo_protocol::provider_plugin::{
    ProviderDisplayPolicy, ProviderPluginManifest, ProviderWasmHook,
};
use nuo_protocol::surface::CatalogShape;
pub use nuo_protocol::surface::{ApiRoot, ProviderPromptCache, RemoteCatalogSource};
use nuo_protocol::{ConnectionAuth, LoginMethod};
use std::borrow::Cow;
use std::sync::{Arc, RwLock};

/// Static-or-owned list of model ids (heap-backed for Provider Plugins).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ModelIdList {
    Static(&'static [&'static str]),
    Owned(Vec<String>),
}

impl Default for ModelIdList {
    fn default() -> Self {
        Self::Static(&[])
    }
}

impl ModelIdList {
    pub const EMPTY: Self = Self::Static(&[]);

    pub fn is_empty(&self) -> bool {
        match self {
            Self::Static(s) => s.is_empty(),
            Self::Owned(v) => v.is_empty(),
        }
    }

    pub fn len(&self) -> usize {
        match self {
            Self::Static(s) => s.len(),
            Self::Owned(v) => v.len(),
        }
    }

    pub fn first(&self) -> Option<&str> {
        match self {
            Self::Static(s) => s.first().copied(),
            Self::Owned(v) => v.first().map(String::as_str),
        }
    }

    pub fn iter(&self) -> Box<dyn Iterator<Item = &str> + '_> {
        match self {
            Self::Static(s) => Box::new(s.iter().copied()),
            Self::Owned(v) => Box::new(v.iter().map(String::as_str)),
        }
    }
}

/// Static-or-owned list of `(header_name, header_value)` pairs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HeaderList {
    Static(&'static [(&'static str, &'static str)]),
    Owned(Vec<(String, String)>),
}

impl Default for HeaderList {
    fn default() -> Self {
        Self::Static(&[])
    }
}

impl HeaderList {
    pub const EMPTY: Self = Self::Static(&[]);

    pub fn is_empty(&self) -> bool {
        match self {
            Self::Static(s) => s.is_empty(),
            Self::Owned(v) => v.is_empty(),
        }
    }

    pub fn iter(&self) -> Box<dyn Iterator<Item = (&str, &str)> + '_> {
        match self {
            Self::Static(s) => Box::new(s.iter().copied()),
            Self::Owned(v) => Box::new(v.iter().map(|(k, v)| (k.as_str(), v.as_str()))),
        }
    }
}

/// Static-or-owned list of per-model wire protocol overrides.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ModelProtocolList {
    Static(&'static [(&'static str, WireProtocol)]),
    Owned(Vec<(String, WireProtocol)>),
}

impl Default for ModelProtocolList {
    fn default() -> Self {
        Self::Static(&[])
    }
}

impl ModelProtocolList {
    pub const EMPTY: Self = Self::Static(&[]);

    pub fn iter(&self) -> Box<dyn Iterator<Item = (&str, WireProtocol)> + '_> {
        match self {
            Self::Static(s) => Box::new(s.iter().copied()),
            Self::Owned(v) => Box::new(v.iter().map(|(k, w)| (k.as_str(), *w))),
        }
    }
}

/// Static or plugin-loaded specification of a model provider surface.
#[derive(Clone)]
pub struct ModelProviderSpec {
    /// Stable identifier of this service surface (e.g. `"openai"`, `"anthropic"`, `"deepseek-api"`).
    pub id: Cow<'static, str>,
    /// Human-readable surface name, from the package's `name`.
    pub label: Cow<'static, str>,
    /// Short package description used for onboarding/connection templates.
    pub description: Option<Cow<'static, str>>,
    /// Authentication lane the surface expects for new connections.
    pub auth: ConnectionAuth,
    /// Preferred OAuth login method for negotiated surfaces, when declared.
    pub default_login_method: Option<LoginMethod>,
    /// Environment variable the surface reads its API key from.
    ///
    /// Declared rather than pattern-matched: two surfaces can share one env var
    /// (a vendor's plan and its gateway do), and that is a fact about the
    /// packages, not something the credential resolver should recognize by id.
    pub api_key_env: Option<Cow<'static, str>>,
    /// The connection-level default endpoint this preset's routes reach.
    pub root_url: Cow<'static, str>,
    /// The `User-Agent` header this preset's routes must send.
    pub user_agent: Option<Cow<'static, str>>,
    /// Baseline capability metadata for the models this provider serves.
    ///
    /// Borrowed for a compiled surface, owned for a Provider Plugin, whose rows
    /// come from its manifest at install time. Both are real baselines: a plugin
    /// declaring a model must be able to say what it can do, or every consumer
    /// falls back to a generic guess.
    pub baselines: Cow<'static, [Model]>,
    /// Only explicitly opted-in origins supply cross-provider capabilities.
    pub shared_profiles: Option<SharedProfiles>,
    /// Exact inference protocol spoken by the preset's default route.
    pub protocol: WireProtocol,
    /// Per-model wire protocol overrides for multi-protocol surfaces.
    pub model_protocols: ModelProtocolList,
    /// Service behavior inherited independently of model protocol selection.
    pub dialect: ProviderDialect,
    /// Explicit transport endpoints for services whose protocol families use different paths.
    pub protocol_roots: Cow<'static, [(WireProtocol, Cow<'static, str>)]>,
    pub catalog_root_url: Option<Cow<'static, str>>,
    /// The model ids the preset initially seeds, in display/activation order.
    pub models: ModelIdList,
    /// Remote model-catalog source layered on top of the compiled baseline.
    pub catalog_source: RemoteCatalogSource,
    /// Static transport headers required by this provider's ingress gateway.
    pub default_headers: HeaderList,
    /// Session-scoped header templates (`{session_id}`, `{request_id}`).
    pub session_headers: HeaderList,
    /// Header templates derived from the endpoint's ingress host.
    pub realm_headers: HeaderList,
    /// Resolve prompt-cache behavior for one exact preset route and model.
    pub prompt_cache: ProviderPromptCache,
    /// Typed binding to the quota/balance implementation this surface uses
    /// (`[INV-PROV-08]`). `None` means the provider exposes no balance query.
    pub quota: Option<QuotaPort>,
    /// How this surface's catalog labels are produced.
    pub display_policy: DisplayPolicy,
    /// Whether this surface's `/responses` endpoint persists turn state and
    /// honours `previous_response_id`.
    pub responses_state: ResponsesState,
    /// Declarative retry-sensitivity profile for this provider surface.
    pub retry_profile: nuo_protocol::RetryProfile,
    /// Vendor-neutral `netune` transport profile (default: `ProviderTransportSpec::STANDARD`).
    pub transport: nuo_protocol::ProviderTransportSpec,
}

/// How a provider's model labels are produced from the catalog.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DisplayPolicy {
    /// Trust the provider: a published label is shown verbatim, and an absent
    /// label leaves the surfaces on the wire id (name-first, id-fallback).
    Native,
    /// The surface publishes bare ids, so labels are lifted structurally
    /// (`deepseek-v4.1-flash` -> `DeepSeek V4.1 Flash`).
    Structural,
}

impl From<ProviderDisplayPolicy> for DisplayPolicy {
    fn from(value: ProviderDisplayPolicy) -> Self {
        match value {
            ProviderDisplayPolicy::Native => Self::Native,
            ProviderDisplayPolicy::Structural => Self::Structural,
        }
    }
}

/// Typed quota/balance port declared by a provider spec (`[INV-PROV-08]`).
///
/// A Provider Plugin declaring the `fetch_usage` WASM hook resolves through
/// [`QuotaPort::Plugin`].
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum QuotaPort {
    /// A Provider Plugin's `fetch_usage` hook.
    ///
    /// There is no other kind: what an account can spend, and how to ask, is part
    /// of the surface's identity, so it belongs to the package rather than to a
    /// typed list of vendor endpoints in the core.
    Plugin(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SharedProfiles {
    pub namespace: String,
    pub models: Vec<nuo_protocol::provider_plugin::ProviderPluginBaseline>,
}

/// Match only an exact id or its declared namespace. Ambiguous origins
/// and unknown variants retain the gateway's own defaults.
pub fn shared_model_profile(
    wire_id: &str,
) -> Option<(
    nuo_protocol::provider_plugin::ProviderPluginBaseline,
    WireProtocol,
)> {
    let (namespace, id) = match wire_id.split_once('/') {
        Some((namespace, id)) => (Some(namespace), id),
        None => (None, wire_id),
    };
    let specs = PLUGIN_SPECS.read().unwrap_or_else(|e| e.into_inner());
    let mut candidates = specs.values().filter_map(|spec| {
        let profiles = spec.shared_profiles.as_ref()?;
        if namespace.is_some_and(|ns| !ns.eq_ignore_ascii_case(&profiles.namespace)) {
            return None;
        }
        let model = profiles
            .models
            .iter()
            .find(|m| m.id.eq_ignore_ascii_case(id))?;
        Some((
            model,
            model
                .protocol
                .unwrap_or_else(|| spec.model_protocol(&model.id)),
        ))
    });
    let (model, protocol) = candidates.next()?;
    candidates
        .next()
        .is_none()
        .then(|| (model.clone(), protocol))
}

impl ModelProviderSpec {
    /// Resolve the label a model row shows for `model`.
    pub fn resolve_display_label(&self, advertised: Option<&str>, model: &str) -> Option<String> {
        match self.display_policy {
            DisplayPolicy::Native => advertised
                .map(clean_model_display_name)
                .filter(|label| !label.is_empty() && label != model),
            DisplayPolicy::Structural => {
                let label = format_model_display_name(advertised, model);
                (label != model).then_some(label)
            }
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        ApiRoot::parse(&self.root_url)?;
        if !self.dialect.supports(self.protocol) {
            return Err(format!(
                "provider `{}` has an incompatible default protocol",
                self.id
            ));
        }
        for (model_id, wire) in self.model_protocols.iter() {
            if !self.dialect.supports(wire) {
                return Err(format!(
                    "provider `{}` has an incompatible protocol override for model `{model_id}`",
                    self.id
                ));
            }
        }
        let mut seen = std::collections::HashSet::new();
        for (wire, root) in self.protocol_roots.iter() {
            if !seen.insert(*wire) {
                return Err(format!("duplicate protocol root for {wire}"));
            }
            ApiRoot::parse(root)?;
        }
        if let Some(root) = &self.catalog_root_url {
            ApiRoot::parse(root)?;
        }
        Ok(())
    }

    pub fn model_protocol(&self, model_id: &str) -> WireProtocol {
        self.model_protocols
            .iter()
            .find(|(id, _)| *id == model_id)
            .map(|(_, protocol)| protocol)
            .unwrap_or(self.protocol)
    }

    pub fn endpoint(&self, protocol: WireProtocol) -> Result<String, String> {
        let root = self
            .protocol_roots
            .iter()
            .find(|(wire, _)| *wire == protocol)
            .map(|(_, root)| root.as_ref())
            .unwrap_or(&self.root_url);
        let root = ApiRoot::parse(root)?;
        Ok(endpoint_for(self.dialect, &root, protocol))
    }

    pub fn catalog_root(&self) -> &str {
        self.catalog_root_url.as_deref().unwrap_or(&self.root_url)
    }
}

/// Suffix algebra resolving an API root to the transport endpoint.
pub fn endpoint_for(_dialect: ProviderDialect, root: &ApiRoot, protocol: WireProtocol) -> String {
    match protocol {
        WireProtocol::GoogleGenerateContent => root.as_str().to_string(),
        WireProtocol::GoogleInteractions => root.append("interactions"),
        WireProtocol::OpenAiChatCompletions => root.append("chat/completions"),
        WireProtocol::OpenAiResponses => root.append("responses"),
        WireProtocol::AnthropicMessages => root.append("messages"),
    }
}

/// Installed Provider Plugin specs (`$XDG_CONFIG_HOME/nuo-server/providers/<id>/provider.toml`).
static PLUGIN_SPECS: RwLock<std::collections::BTreeMap<String, Arc<ModelProviderSpec>>> =
    RwLock::new(std::collections::BTreeMap::new());

/// User-declared provider specs from `model_providers.toml`.
static USER_SPECS: RwLock<std::collections::BTreeMap<String, UserProviderEntry>> =
    RwLock::new(std::collections::BTreeMap::new());

struct UserProviderEntry {
    // Direct registrations have no source declaration to compare on reload.
    declaration: Option<UserDeclaredProvider>,
    spec: Arc<ModelProviderSpec>,
}

/// Convert a validated [`ProviderPluginManifest`] into a canonical [`ModelProviderSpec`].
pub fn model_provider_spec_from_manifest(
    m: &ProviderPluginManifest,
) -> Result<ModelProviderSpec, String> {
    let quota = if m.has_wasm_hook(ProviderWasmHook::FetchUsage) {
        Some(QuotaPort::Plugin(m.id.clone()))
    } else {
        None
    };
    let (auth, default_login_method) = if let Some(oauth) = m.auth.oauth.as_ref() {
        let method = match oauth.flow {
            nuo_protocol::ProviderOAuthFlow::Pkce => LoginMethod::Browser,
            nuo_protocol::ProviderOAuthFlow::Device => LoginMethod::Device,
        };
        (ConnectionAuth::negotiated(m.id.clone()), Some(method))
    } else {
        (ConnectionAuth::Static, None)
    };
    let spec = ModelProviderSpec {
        id: Cow::Owned(m.id.clone()),
        label: Cow::Owned(m.name.clone()),
        description: m.description.clone().map(Cow::Owned),
        auth,
        default_login_method,
        api_key_env: m.auth.api_key_env.clone().map(Cow::Owned),
        root_url: Cow::Owned(m.root_url.clone()),
        user_agent: m.user_agent.clone().map(Cow::Owned),
        shared_profiles: m.model_namespace.as_ref().map(|namespace| SharedProfiles {
            namespace: namespace.clone(),
            models: m.baselines.clone(),
        }),
        baselines: Cow::Owned(
            m.baselines
                .iter()
                .map(|baseline| Model {
                    id: Box::leak(baseline.id.clone().into_boxed_str()),
                    family: Box::leak(
                        baseline
                            .family
                            .clone()
                            .unwrap_or_else(|| m.id.clone())
                            .into_boxed_str(),
                    ),
                    context_window: baseline.context_window,
                    thinking: baseline.reasoning,
                    tool_call: baseline.tool_call,
                    vision: baseline.vision,
                    effort_levels: Box::leak(baseline.effort_levels.clone().into_boxed_slice()),
                    wire_entities: None,
                })
                .collect(),
        ),
        protocol: m.default_protocol,
        model_protocols: ModelProtocolList::Owned(
            m.model_protocols
                .iter()
                .map(|(k, v)| (k.clone(), *v))
                .collect(),
        ),
        dialect: m.dialect,
        protocol_roots: Cow::Owned(
            m.protocol_roots
                .iter()
                .map(|pr| (pr.protocol, Cow::Owned(pr.root_url.clone())))
                .collect(),
        ),
        catalog_root_url: m.catalog.root_url.clone().map(Cow::Owned),
        models: ModelIdList::Owned(m.models.clone()),
        catalog_source: m.resolve_catalog_source(),
        default_headers: HeaderList::Owned(
            m.headers
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
        ),
        session_headers: HeaderList::Owned(
            m.session_headers
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
        ),
        realm_headers: HeaderList::Owned(
            m.realm_headers
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
        ),
        prompt_cache: m.prompt_cache.clone().unwrap_or_default(),
        quota,
        display_policy: m.display_policy.into(),
        responses_state: m.responses_state,
        retry_profile: m.retry_profile,
        transport: m.transport.clone(),
    };
    spec.validate()?;
    Ok(spec)
}

/// Synchronize discovered Provider Plugin packages into the live provider spec registry.
pub fn sync_provider_plugin_specs(plugins: &[ProviderPluginManifest]) -> Result<(), String> {
    let mut next = std::collections::BTreeMap::new();
    for plugin in plugins {
        let spec = model_provider_spec_from_manifest(plugin)?;
        next.insert(plugin.id.clone(), Arc::new(spec));
    }

    // A plugin's declared baselines have to reach `resolve`, not just sit on the
    // spec: `ModelProviderSpec.baselines` feeds display and derivation, while
    // request-time capability reads go through `nuo_protocol::model::resolve`.
    // Replaced wholesale on every sync, so an uninstalled package's models stop
    // resolving instead of lingering as ghosts.
    let declared: Vec<Model> = next
        .values()
        .flat_map(|spec| spec.baselines.iter().copied())
        .collect();
    nuo_protocol::model::set_declared_models(declared);

    // Rate cards ride the same sync and are replaced wholesale for the same
    // reason: an uninstalled package must stop pricing routes it no longer serves.
    let mut pricing: std::collections::BTreeMap<String, Vec<nuo_protocol::ProviderPluginPricing>> =
        plugins
            .iter()
            .filter(|plugin| !plugin.pricing.is_empty())
            .map(|plugin| (plugin.id.clone(), plugin.pricing.clone()))
            .collect();
    // Relays keep the upstream namespace when a direct API has an "-api"
    // suffix. Only publish a matching, explicitly declared namespace, and
    // never shadow an installed surface that owns that ID.
    for plugin in plugins.iter().filter(|plugin| !plugin.pricing.is_empty()) {
        if let Some(namespace) = plugin.model_namespace.as_deref()
            && plugin.id.strip_suffix("-api") == Some(namespace)
            && !next.contains_key(namespace)
        {
            pricing.insert(namespace.to_owned(), plugin.pricing.clone());
        }
    }
    nuo_protocol::pricing::set_declared_pricing(pricing);

    *PLUGIN_SPECS.write().unwrap_or_else(|e| e.into_inner()) = next;
    Ok(())
}

/// Look up a provider specification by its stable id: installed Provider Plugins
/// first, then user-declared providers from `model_providers.toml`.
pub fn model_provider_spec(id: &str) -> Option<Arc<ModelProviderSpec>> {
    let canonical = canonical_provider_id(id).unwrap_or_else(|| id.to_string());
    {
        let map = PLUGIN_SPECS.read().unwrap_or_else(|e| e.into_inner());
        if let Some(spec) = map.get(id).or_else(|| map.get(&canonical)) {
            return Some(spec.clone());
        }
    }
    user_declared_provider_spec(id).or_else(|| user_declared_provider_spec(&canonical))
}

/// Installed Provider Plugin surfaces in stable id order.
///
/// User-declared endpoints from `model_providers.toml` are deliberately
/// excluded: they are already connection targets created through the generic
/// custom-provider flow and must not appear as curated add-connection
/// templates.
#[must_use]
pub fn provider_catalog_specs() -> Vec<Arc<ModelProviderSpec>> {
    PLUGIN_SPECS
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .values()
        .cloned()
        .collect()
}

/// The spec for an installed Provider Plugin, if any.
pub fn plugin_provider_spec(id: &str) -> Option<Arc<ModelProviderSpec>> {
    PLUGIN_SPECS
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .get(id)
        .cloned()
}

/// The user-declared spec for a provider id, if the host declared one.
pub fn user_declared_provider_spec(id: &str) -> Option<Arc<ModelProviderSpec>> {
    USER_SPECS
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .get(id)
        .map(|entry| entry.spec.clone())
}

/// Register a single user-declared provider spec, rejecting an id already owned
/// by an installed Provider Plugin.
pub fn register_user_declared_provider(
    spec: ModelProviderSpec,
) -> Result<Arc<ModelProviderSpec>, String> {
    if PLUGIN_SPECS
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .contains_key(spec.id.as_ref())
    {
        return Err(format!(
            "provider `{}` collides with an installed Provider Plugin",
            spec.id
        ));
    }
    spec.validate()?;
    let spec = Arc::new(spec);
    USER_SPECS
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .insert(
            spec.id.to_string(),
            UserProviderEntry {
                declaration: None,
                spec: spec.clone(),
            },
        );
    Ok(spec)
}

/// Synchronize user-declared provider definitions from `model_providers.toml`.
pub fn sync_user_declared_providers(
    declared: &impl AsRef<std::collections::BTreeMap<String, UserDeclaredProvider>>,
) -> Result<(), String> {
    let mut next = std::collections::BTreeMap::new();
    for (id, provider) in declared.as_ref() {
        provider.validate(id)?;
        let wire = provider
            .default_protocol
            .unwrap_or(WireProtocol::OpenAiChatCompletions);
        let dialect = provider.dialect.unwrap_or_default();
        let catalog_source = provider.catalog.clone().unwrap_or_else(|| {
            RemoteCatalogSource::Endpoint(CatalogShape::from_wire_protocol(wire))
        });
        let spec = ModelProviderSpec {
            id: Cow::Owned(id.clone()),
            label: Cow::Owned(provider.label.clone().unwrap_or_else(|| id.clone())),
            description: None,
            auth: ConnectionAuth::Static,
            default_login_method: None,
            api_key_env: provider.api_key_env.clone().map(Cow::Owned),
            shared_profiles: None,
            baselines: Cow::Borrowed(&[]),
            session_headers: HeaderList::Owned(
                provider
                    .session_headers
                    .clone()
                    .unwrap_or_default()
                    .into_iter()
                    .collect(),
            ),
            realm_headers: HeaderList::Owned(
                provider
                    .realm_headers
                    .clone()
                    .unwrap_or_default()
                    .into_iter()
                    .collect(),
            ),
            root_url: Cow::Owned(provider.root_url.clone()),
            user_agent: provider.user_agent.clone().map(Cow::Owned),
            protocol: wire,
            model_protocols: ModelProtocolList::EMPTY,
            dialect,
            protocol_roots: Cow::Owned(
                provider
                    .protocol_roots
                    .iter()
                    .map(|(wire, root)| (*wire, Cow::Owned(root.clone())))
                    .collect(),
            ),
            catalog_root_url: provider.catalog_root_url.clone().map(Cow::Owned),
            models: ModelIdList::EMPTY,
            catalog_source,
            default_headers: HeaderList::Owned(
                provider
                    .headers
                    .clone()
                    .unwrap_or_default()
                    .into_iter()
                    .collect(),
            ),
            prompt_cache: provider.prompt_cache.clone().unwrap_or_default(),
            quota: None,
            display_policy: DisplayPolicy::Native,
            responses_state: ResponsesState::Stateless,
            retry_profile: provider
                .retry_profile
                .unwrap_or(nuo_protocol::RetryProfile::Standard),
            transport: nuo_protocol::ProviderTransportSpec::STANDARD,
        };
        spec.validate()?;
        next.insert(
            id.clone(),
            UserProviderEntry {
                declaration: Some(provider.clone()),
                spec: Arc::new(spec),
            },
        );
    }
    // derive_channel checks Arc identity across credential binding. Reuse only
    // the current, identical declaration so a remove/re-add still invalidates it.
    let mut current = USER_SPECS.write().unwrap_or_else(|e| e.into_inner());
    for (id, entry) in &mut next {
        if let Some(previous) = current.get(id)
            && previous.declaration == entry.declaration
        {
            entry.spec = previous.spec.clone();
        }
    }
    *current = next;
    Ok(())
}
