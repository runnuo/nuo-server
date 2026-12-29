//! Provider Plugin host bridge.
//!
//! Discovers installed Provider Plugins under
//! `$XDG_CONFIG_HOME/nuo-server/providers/<id>/`, syncs their
//! [`nuo_model_routing::ModelProviderSpec`] and declarative `[auth.oauth]` surfaces,
//! enforces SHA-256 Admission (`__provider_plugins__`) before running any Core
//! WASM hook, and bridges WASM hooks onto:
//!
//! - Control-plane quota (`fetch_usage` -> `ProviderQuotaData`)
//! - Control-plane catalog (`fetch_catalog` -> `RemoteCatalogUpdate`)
//! - Data-plane transport middleware (`ProviderPipeline`: `reshape_body`,
//!   `encode_body`, `sign_request`, `transform_event`)

use std::borrow::Cow;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::provider_plugins::{ProviderPluginRegistry, check_provider_plugin_admission};
use crate::wasm::{
    CompiledWasmProvider, ProviderSandboxPolicy, ProviderStateBinding, WasmProviderSession,
    WasmReshapedEnvelope, WasmSignedRequest, WasmTransformedFrame, compile_provider_plugin,
};
use nuo_model_routing::RemoteCatalogUpdate;
use nuo_model_routing::auth::{
    ClientAuthMethod, DeviceFlowMode, OAuthConfig, OAuthProvider, PkceMode, PortMode,
    register_oauth_provider,
};
use nuo_model_wire::transport::RequestBuilder;
use nuo_model_wire::{
    BodyCodecPhase, EnvelopePhase, ProviderFault, ProviderPipeline, RequestSignerPhase,
    ReshapedEnvelope, StreamMetrics, StreamTransformer, TransformedFrame,
};
use nuo_persistence::db::PersistenceHandle;
use nuo_persistence::db::provider_state::PersistenceProviderStateStore;
use nuo_protocol::auth::ResolvedAuth;
use nuo_protocol::{
    ConnectionUsageState, DiscoveredModel, ModelListError, ProviderError, ProviderErrorKind,
    ProviderOAuthFlow, ProviderPluginOAuthSpec, ProviderQuotaData, ProviderStateScope,
    ProviderWasmHook, ResolvedProviderPlugin,
};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

/// Discover all installed Provider Plugins, register their specs into
/// `nuo-model-routing`, and register any declarative `[auth.oauth]` surfaces.
///
/// Re-scans the providers directory: this is both the boot population and the
/// body of `/provider reload`. Syncing an empty set is deliberate — it clears
/// specs left behind by packages removed since the last scan, so an uninstalled
/// surface cannot keep routing.
pub fn init_provider_plugins() {
    let registry = ProviderPluginRegistry::reload();
    let manifests: Vec<_> = registry
        .plugins
        .values()
        .map(|p| p.manifest.clone())
        .collect();
    install_manifests(&manifests);
}

pub fn install_manifests(plugins: &[nuo_protocol::ProviderPluginManifest]) {
    if let Err(error) = nuo_model_routing::sync_provider_plugin_specs(plugins) {
        tracing::warn!(%error, "could not sync provider plugin specs");
    }
    for plugin in plugins {
        if let Some(ref oauth) = plugin.auth.oauth {
            let provider = DeclarativePluginOAuthProvider::new(
                plugin.id.clone(),
                oauth.clone(),
                plugin.user_agent.clone(),
            );
            register_oauth_provider(Arc::new(provider));
        }
    }
}

struct DeclarativePluginOAuthProvider {
    id: String,
    spec: ProviderPluginOAuthSpec,
    user_agent: Option<String>,
}

impl DeclarativePluginOAuthProvider {
    fn new(id: String, spec: ProviderPluginOAuthSpec, user_agent: Option<String>) -> Self {
        Self {
            id,
            spec,
            user_agent,
        }
    }
}

/// Keep the registered URI verbatim for the issuer, but bind only a literal
/// loopback address. Never use a plugin-supplied hostname for DNS resolution.
fn loopback_callback(raw: &str) -> Option<(&'static str, u16, String)> {
    let uri: http::Uri = raw.parse().ok()?;
    let host = uri.host()?;
    let bind = match host {
        "localhost" | "127.0.0.1" => "127.0.0.1",
        "[::1]" => "::1",
        _ => return None,
    };
    let port = uri.port_u16().filter(|port| *port != 0)?;
    let path = uri.path();
    // The callback server compares the raw HTTP path. Reject userinfo, query
    // strings and paths a browser could normalize before making the request.
    if raw != format!("http://{host}:{port}{path}")
        || !path.starts_with('/')
        || path.contains("//")
        || path.split('/').any(|segment| matches!(segment, "." | ".."))
        || !path
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/-_.~".contains(&b))
    {
        return None;
    }
    Some((bind, port, path.to_owned()))
}

impl OAuthProvider for DeclarativePluginOAuthProvider {
    fn provider_ids(&self) -> Vec<Cow<'static, str>> {
        vec![Cow::Owned(self.id.clone())]
    }

    fn config(&self) -> OAuthConfig {
        let mut builder = OAuthConfig::builder(self.id.clone())
            .client_id(self.spec.client_id.clone())
            .token_url(self.spec.token_url.clone())
            .scope(self.spec.scopes.join(" "));

        if let Some(ref secret) = self.spec.client_secret {
            builder = builder
                .client_secret(secret.clone())
                .client_auth_method(ClientAuthMethod::RequestBody);
        }
        if let Some(ref ua) = self.user_agent {
            builder = builder.user_agent(ua.clone());
        }
        match self.spec.flow {
            ProviderOAuthFlow::Pkce => {
                if let Some(ref auth_url) = self.spec.authorize_url {
                    builder = builder.authorize_url(auth_url.clone());
                }
                builder = builder
                    .pkce_mode(PkceMode::S256)
                    .device_flow(DeviceFlowMode::Disabled);
                if self
                    .spec
                    .extra_authorize_params
                    .keys()
                    .chain(self.spec.extra_token_params.keys())
                    .any(|key| key.eq_ignore_ascii_case("redirect_uri"))
                {
                    return builder.browser_login(false).build();
                }
                if let Some(redirect) = &self.spec.redirect_uri {
                    let Some((bind, port, path)) = loopback_callback(redirect) else {
                        return builder.browser_login(false).build();
                    };
                    builder = builder
                        .oauth_host(bind)
                        .oauth_port(port)
                        .port_mode(PortMode::Fixed(port))
                        .oauth_path(path)
                        .custom_redirect_uri(redirect.clone());
                }
            }
            ProviderOAuthFlow::Device => {
                if let Some(ref redirect_uri) = self.spec.redirect_uri {
                    builder = builder.custom_redirect_uri(redirect_uri.clone());
                }
                if let Some(ref dev_url) = self.spec.device_url {
                    builder = builder.device_authorization_url(dev_url.clone());
                }
                builder = builder
                    .browser_login(false)
                    .device_flow(DeviceFlowMode::Rfc8628);
            }
        }
        for (k, v) in &self.spec.extra_authorize_params {
            builder = builder.extra_authorize_param(k.clone(), v.clone());
        }
        for (k, v) in &self.spec.extra_token_params {
            builder = builder.extra_token_param(k.clone(), v.clone());
        }
        builder.build()
    }
}

/// Evaluate Admission and load a compiled WASM module for `provider_id`.
fn load_admitted_wasm(
    provider_id: &str,
    required_hook: ProviderWasmHook,
    persistence: &PersistenceHandle,
) -> Result<(ResolvedProviderPlugin, Arc<CompiledWasmProvider>), String> {
    let plugin = ProviderPluginRegistry::load_one(provider_id)
        .ok_or_else(|| format!("provider plugin '{provider_id}' is not installed"))?;
    if !plugin.manifest.has_wasm_hook(required_hook) {
        return Err(format!(
            "provider plugin '{provider_id}' does not declare WASM hook '{}'",
            required_hook.as_str()
        ));
    }
    let admission = check_provider_plugin_admission(persistence, &plugin, now_unix_s());
    if !admission.is_admitted() {
        return Err(format!(
            "provider plugin '{provider_id}' WASM hook '{}' blocked by Admission ({}); run `/provider approve {provider_id}`",
            required_hook.as_str(),
            admission.as_str()
        ));
    }
    let compiled = compile_provider_plugin(&plugin)
        .map_err(|e| format!("failed to compile provider plugin '{provider_id}' wasm: {e}"))?;
    Ok((plugin, compiled))
}

/// Run a declared hook without network, host secrets or conversation state.
pub fn test_offline_hook(
    plugin: &ResolvedProviderPlugin,
    name: &str,
    input: &Value,
) -> Result<Value, String> {
    let spec = plugin.manifest.wasm.as_ref().ok_or("no wasm module")?;
    let hook = spec
        .hooks
        .iter()
        .find(|hook| hook.as_str() == name)
        .ok_or("undeclared hook")?;
    let mut policy = sandbox_policy_for(plugin, None, None);
    policy.permissions = Default::default();
    let compiled = compile_provider_plugin(plugin).map_err(|e| e.to_string())?;
    compiled
        .call_hook(*hook, input, &policy)
        .map_err(|e| e.to_string())
}

fn sandbox_policy_for(
    plugin: &ResolvedProviderPlugin,
    injected_auth: Option<(String, String)>,
    state: Option<ProviderStateBinding>,
) -> ProviderSandboxPolicy {
    let wasm = plugin.manifest.wasm.as_ref();
    ProviderSandboxPolicy {
        provider_id: plugin.manifest.id.clone(),
        permissions: plugin.manifest.permissions.clone(),
        // The manifest's `user_agent` is the surface's declared identity. It has
        // to reach the plugin's own egress calls, not just the inference profile,
        // or a catalog fetch would present a fingerprint the surface never
        // declared.
        user_agent: plugin.manifest.user_agent.clone(),
        // Control-plane calls (catalog, quota, credential exchange) run outside a
        // conversation and pass `None`; data-plane hooks get the conversation's
        // scope, so a ledger written on one turn is readable on the next.
        state,
        injected_auth,
        transport_profile: plugin.manifest.transport.for_unary().clone(),
        max_memory_bytes: wasm
            .map(|w| w.max_memory_bytes)
            .unwrap_or(nuo_protocol::DEFAULT_WASM_MAX_MEMORY_BYTES),
        max_fuel: wasm
            .map(|w| w.max_fuel)
            .unwrap_or(nuo_protocol::DEFAULT_WASM_MAX_FUEL),
        timeout: Duration::from_millis(
            wasm.map(|w| w.timeout_ms)
                .unwrap_or(nuo_protocol::DEFAULT_WASM_TIMEOUT_MS),
        ),
        cancel_token: CancellationToken::new(),
    }
}

/// Resolve the effective streaming [`nuo_protocol::TransportProfile`] for a
/// Provider Plugin, failing closed to [`nuo_protocol::TransportProfile::STANDARD`]
/// if the plugin declares a custom transport profile and is not admitted.
pub fn admitted_stream_transport_profile(
    database: impl FnOnce() -> PersistenceHandle,
    provider_id: &str,
) -> nuo_protocol::TransportProfile {
    let Some(plugin) = ProviderPluginRegistry::load_one(provider_id) else {
        return nuo_protocol::TransportProfile::STANDARD;
    };
    if plugin.manifest.transport.is_standard() {
        return nuo_protocol::TransportProfile::STANDARD;
    }
    let persistence = database();
    let admission = check_provider_plugin_admission(&persistence, &plugin, now_unix_s());
    if !admission.is_admitted() {
        tracing::warn!(
            provider_id,
            admission = admission.as_str(),
            "provider plugin custom transport profile blocked by Admission; falling back to standard"
        );
        return nuo_protocol::TransportProfile::STANDARD;
    }
    plugin.manifest.transport.for_stream().clone()
}

/// Execute a Provider Plugin's `fetch_usage` WASM hook.
pub async fn fetch_plugin_usage(
    provider_id: &str,
    base_url: &str,
    api_key: &str,
    project: Option<&str>,
    persistence: &PersistenceHandle,
) -> ConnectionUsageState {
    let (plugin, compiled) =
        match load_admitted_wasm(provider_id, ProviderWasmHook::FetchUsage, persistence) {
            Ok(pair) => pair,
            Err(err) => return ConnectionUsageState::Error(err),
        };
    let injected_auth = Some(("Authorization".to_string(), format!("Bearer {api_key}")));
    let policy = sandbox_policy_for(&plugin, injected_auth, None);
    let mut input = json!({
        "base_url": base_url,
        "project": project,
    });
    if plugin.manifest.permissions.raw_credential {
        input["api_key"] = json!(api_key);
    }
    let res = tokio::task::spawn_blocking(move || {
        compiled.call_hook(ProviderWasmHook::FetchUsage, &input, &policy)
    })
    .await;
    match res {
        Ok(Ok(val)) => match serde_json::from_value::<nuo_protocol::ProviderUsage>(val.clone()) {
            Ok(usage) => ConnectionUsageState::Available(Box::new(usage)),
            Err(_) => match serde_json::from_value::<ProviderQuotaData>(val) {
                Ok(quota) => {
                    ConnectionUsageState::Available(Box::new(nuo_protocol::ProviderUsage {
                        quota: Some(quota),
                        ..Default::default()
                    }))
                }
                Err(err) => ConnectionUsageState::Error(format!(
                    "provider plugin '{provider_id}' returned invalid usage payload: {err}"
                )),
            },
        },
        Ok(Err(err)) => ConnectionUsageState::Error(err.to_string()),
        Err(err) => ConnectionUsageState::Error(format!("wasm worker join error: {err}")),
    }
}

/// Execute a Provider Plugin's `fetch_catalog` WASM hook.
pub async fn fetch_plugin_catalog(
    provider_id: &str,
    base_url: &str,
    api_key: Option<&str>,
    persistence: &PersistenceHandle,
) -> Result<RemoteCatalogUpdate, ModelListError> {
    let (plugin, compiled) =
        load_admitted_wasm(provider_id, ProviderWasmHook::FetchCatalog, persistence)
            .map_err(ModelListError::BadEndpoint)?;
    let injected_auth = api_key
        .filter(|k| !k.trim().is_empty())
        .map(|k| ("Authorization".to_string(), format!("Bearer {k}")));
    let policy = sandbox_policy_for(&plugin, injected_auth, None);
    let mut input = json!({
        "base_url": base_url,
    });
    if plugin.manifest.permissions.raw_credential
        && let Some(key) = api_key
    {
        input["api_key"] = json!(key);
    }
    let val = tokio::task::spawn_blocking(move || {
        compiled.call_hook(ProviderWasmHook::FetchCatalog, &input, &policy)
    })
    .await
    .map_err(|e| ModelListError::Http(format!("wasm worker join error: {e}")))?
    .map_err(|e| ModelListError::Http(e.to_string()))?;

    parse_plugin_catalog_response(val)
}

#[derive(serde::Deserialize)]
struct PluginCatalogModel {
    id: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    family: Option<String>,
    #[serde(default)]
    context_window: Option<usize>,
    #[serde(default)]
    max_output_tokens: Option<u32>,
    #[serde(default)]
    reasoning: Option<bool>,
    #[serde(default)]
    tool_call: Option<bool>,
    #[serde(default)]
    vision: Option<bool>,
    #[serde(default)]
    effort_levels: Option<Vec<String>>,
    #[serde(default)]
    default_effort: Option<String>,
}

#[derive(serde::Deserialize)]
struct PluginCatalogPayload {
    models: Vec<PluginCatalogModel>,
}

fn parse_plugin_catalog_response(val: Value) -> Result<RemoteCatalogUpdate, ModelListError> {
    let payload: PluginCatalogPayload =
        serde_json::from_value(val).map_err(|e| ModelListError::Parse(e.to_string()))?;
    let models = payload
        .models
        .into_iter()
        .map(|m| DiscoveredModel {
            id: m.id,
            name: m.name,
            family: m.family,
            context_window: m.context_window,
            max_output_tokens: m.max_output_tokens,
            reasoning: m.reasoning,
            tool_call: m.tool_call,
            vision: m.vision,
            effort_levels: m.effort_levels,
            default_effort: m.default_effort,
            ..Default::default()
        })
        .collect();
    Ok(RemoteCatalogUpdate::Modified { models, etag: None })
}

/// Build a [`ProviderPipeline`] for a Provider Plugin that declares data-plane
/// WASM hooks (`reshape_body`, `encode_body`, `sign_request`, `transform_event`).
///
/// `session_id` is the conversation the pipeline serves. When it is present,
/// every hook in this pipeline runs with a
/// `ProviderStateBinding` scoped to
/// (plugin, connection, conversation), which is what lets a surface keep
/// cross-turn bookkeeping without a core table shaped after it.
///
/// Returns `None` when the provider is not a plugin, declares no pipeline hooks,
/// or fails Admission (failing closed).
pub fn build_plugin_pipeline(
    database: impl FnOnce() -> PersistenceHandle,
    provider_id: &str,
    connection_id: &str,
    session_id: Option<&str>,
) -> Option<ProviderPipeline> {
    // Resolved after the cheap early-outs: a built-in surface must not spin up the
    // datastore merely to discover it has no plugin hooks.
    let plugin = ProviderPluginRegistry::load_one(provider_id)?;
    let wasm = plugin.manifest.wasm.as_ref()?;
    if !wasm.has_pipeline_hooks() {
        return None;
    }
    let persistence = database();
    let admission = check_provider_plugin_admission(&persistence, &plugin, now_unix_s());
    if !admission.is_admitted() {
        tracing::warn!(
            provider_id,
            admission = admission.as_str(),
            "provider plugin pipeline hooks blocked by Admission; failing closed"
        );
        return None;
    }
    let compiled = match compile_provider_plugin(&plugin) {
        Ok(c) => c,
        Err(error) => {
            tracing::warn!(provider_id, %error, "failed to compile provider plugin wasm");
            return None;
        }
    };
    let state = plugin_state_binding(
        provider_id,
        connection_id,
        session_id,
        Arc::new(PersistenceProviderStateStore::new(persistence)),
    );
    let policy = sandbox_policy_for(&plugin, None, state);
    let mut builder = ProviderPipeline::builder();
    if wasm.has_hook(ProviderWasmHook::ReshapeBody) {
        builder = builder.with_envelope(WasmEnvelopePhase {
            compiled: Arc::clone(&compiled),
            policy: policy.clone(),
        });
    }
    if wasm.has_hook(ProviderWasmHook::EncodeBody) {
        builder = builder.with_codec(WasmBodyCodecPhase {
            compiled: Arc::clone(&compiled),
            policy: policy.clone(),
        });
    }
    if wasm.has_hook(ProviderWasmHook::SignRequest) {
        builder = builder.with_signer(WasmRequestSignerPhase {
            compiled: Arc::clone(&compiled),
            policy: policy.clone(),
            allow_raw_credential: plugin.manifest.permissions.raw_credential,
        });
    }
    if wasm.has_hook(ProviderWasmHook::TransformEvent) {
        builder = builder.with_stream_transformer(WasmStreamTransformer {
            compiled: Arc::clone(&compiled),
            policy: policy.clone(),
            session: Mutex::new(None),
        });
    }
    if wasm.has_hook(ProviderWasmHook::ParseResponse) {
        builder = builder.with_response_phase(WasmResponsePhase {
            compiled: Arc::clone(&compiled),
            policy: policy.clone(),
        });
    }
    if wasm.has_hook(ProviderWasmHook::MapError) {
        builder = builder.with_error_classifier(WasmErrorPhase { compiled, policy });
    }
    Some(builder.build())
}

/// Parse a non-streaming upstream body through the plugin's `parse_response`.
///
/// The guest returns a canonical `ProviderCompletion`; the host validates it by
/// decoding, so a malformed hook output is a protocol error rather than a
/// silently-empty answer.
struct WasmResponsePhase {
    compiled: Arc<CompiledWasmProvider>,
    policy: ProviderSandboxPolicy,
}

impl nuo_model_wire::ResponsePhase for WasmResponsePhase {
    fn parse_completion(
        &self,
        raw: &serde_json::Value,
    ) -> Result<nuo_protocol::ProviderCompletion, ProviderError> {
        let out = self
            .compiled
            .call_hook(
                ProviderWasmHook::ParseResponse,
                &json!({ "body": raw }),
                &self.policy,
            )
            .map_err(|e| {
                ProviderError::new(
                    self.policy.provider_id.clone(),
                    ProviderErrorKind::Protocol,
                    format!("wasm parse_response failed: {e}"),
                )
            })?;
        serde_json::from_value::<nuo_protocol::ProviderCompletion>(out).map_err(|e| {
            ProviderError::new(
                self.policy.provider_id.clone(),
                ProviderErrorKind::Protocol,
                format!("invalid wasm parse_response output: {e}"),
            )
        })
    }
}

/// Let the plugin classify an upstream failure before the executor's generic
/// classification runs.
struct WasmErrorPhase {
    compiled: Arc<CompiledWasmProvider>,
    policy: ProviderSandboxPolicy,
}

#[derive(serde::Deserialize)]
struct WasmClassifiedError {
    kind: nuo_protocol::ProviderErrorKind,
    message: String,
    #[serde(default)]
    retry_after_ms: Option<u64>,
}

impl nuo_model_wire::ErrorClassifierPhase for WasmErrorPhase {
    fn classify(&self, status: u16, body: &str) -> Option<ProviderError> {
        // A classifier that cannot run must not turn a served failure into a
        // different failure: the executor's own classification is still correct,
        // so a hook fault defers to it rather than masking the upstream status.
        let out = match self.compiled.call_hook(
            ProviderWasmHook::MapError,
            &json!({ "status": status, "body": body }),
            &self.policy,
        ) {
            Ok(out) => out,
            Err(error) => {
                tracing::warn!(
                    provider_id = %self.policy.provider_id,
                    %error,
                    "wasm map_error failed; deferring to the generic classification"
                );
                return None;
            }
        };
        if out.is_null() {
            return None;
        }
        let classified: WasmClassifiedError = match serde_json::from_value(out) {
            Ok(classified) => classified,
            Err(error) => {
                tracing::warn!(
                    provider_id = %self.policy.provider_id,
                    %error,
                    "invalid wasm map_error output; deferring to the generic classification"
                );
                return None;
            }
        };
        let error = ProviderError::new(
            self.policy.provider_id.clone(),
            classified.kind,
            classified.message,
        )
        .with_status(status);
        Some(match classified.retry_after_ms {
            Some(ms) => error.retryable(Some(ms)),
            None if matches!(
                classified.kind,
                ProviderErrorKind::RateLimited
                    | ProviderErrorKind::Unavailable
                    | ProviderErrorKind::Timeout
                    | ProviderErrorKind::Transport
                    | ProviderErrorKind::Unreachable
            ) =>
            {
                error.retryable(None)
            }
            None => error,
        })
    }
}

/// The scope a pipeline's hooks run under, or `None` when the caller has no
/// conversation.
///
/// A hook that must keep a ledger (a session id, a per-round request counter)
/// needs all three dimensions. Dropping `connection_id` would let two
/// connections to the same surface share a ledger minted for one account, so the
/// scope is built in exactly one place and asserted against all three inputs.
fn plugin_state_binding(
    provider_id: &str,
    connection_id: &str,
    session_id: Option<&str>,
    store: Arc<dyn nuo_protocol::ProviderStateStore>,
) -> Option<ProviderStateBinding> {
    let thread = session_id.filter(|id| !id.trim().is_empty())?;
    Some(ProviderStateBinding {
        store,
        scope: ProviderStateScope {
            provider_id: provider_id.to_string(),
            connection: connection_id.to_string(),
            thread: thread.to_string(),
        },
    })
}

struct WasmEnvelopePhase {
    compiled: Arc<CompiledWasmProvider>,
    policy: ProviderSandboxPolicy,
}

impl EnvelopePhase for WasmEnvelopePhase {
    fn reshape_body(
        &self,
        context: &nuo_model_wire::EnvelopeContext<'_>,
    ) -> Result<ReshapedEnvelope, ProviderError> {
        let out = self
            .compiled
            .call_hook(
                ProviderWasmHook::ReshapeBody,
                &json!({
                    "body": context.body,
                    "model": context.model,
                    "project": context.project,
                }),
                &self.policy,
            )
            .map_err(|e| {
                ProviderError::new(
                    self.policy.provider_id.clone(),
                    ProviderErrorKind::Protocol,
                    format!("wasm reshape_body failed: {e}"),
                )
            })?;
        let reshaped: WasmReshapedEnvelope = serde_json::from_value(out).map_err(|e| {
            ProviderError::new(
                self.policy.provider_id.clone(),
                ProviderErrorKind::Protocol,
                format!("invalid wasm reshape_body output: {e}"),
            )
        })?;
        Ok(ReshapedEnvelope {
            body: reshaped.body,
            identity_headers: reshaped.identity_headers,
        })
    }
}

struct WasmBodyCodecPhase {
    compiled: Arc<CompiledWasmProvider>,
    policy: ProviderSandboxPolicy,
}

impl BodyCodecPhase for WasmBodyCodecPhase {
    fn encode_body(&self, body_bytes: &[u8]) -> Result<Vec<u8>, ProviderError> {
        use base64::Engine as _;
        let encoded_in = base64::engine::general_purpose::STANDARD.encode(body_bytes);
        let out = self
            .compiled
            .call_hook(
                ProviderWasmHook::EncodeBody,
                &json!({ "body_base64": encoded_in }),
                &self.policy,
            )
            .map_err(|e| {
                ProviderError::new(
                    self.policy.provider_id.clone(),
                    ProviderErrorKind::Protocol,
                    format!("wasm encode_body failed: {e}"),
                )
            })?;
        let out_b64 = out
            .get("body_base64")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                ProviderError::new(
                    self.policy.provider_id.clone(),
                    ProviderErrorKind::Protocol,
                    "wasm encode_body output missing 'body_base64'",
                )
            })?;
        base64::engine::general_purpose::STANDARD
            .decode(out_b64)
            .map_err(|e| {
                ProviderError::new(
                    self.policy.provider_id.clone(),
                    ProviderErrorKind::Protocol,
                    format!("wasm encode_body returned invalid base64: {e}"),
                )
            })
    }
}

#[derive(Clone)]
struct WasmRequestSignerPhase {
    compiled: Arc<CompiledWasmProvider>,
    policy: ProviderSandboxPolicy,
    allow_raw_credential: bool,
}

impl RequestSignerPhase for WasmRequestSignerPhase {
    fn clone_box_signer(&self) -> Box<dyn RequestSignerPhase> {
        Box::new(self.clone())
    }

    fn sign_request(
        &self,
        mut req: RequestBuilder,
        body_bytes: &[u8],
        auth: &ResolvedAuth,
    ) -> Result<RequestBuilder, ProviderError> {
        use base64::Engine as _;
        let body_b64 = base64::engine::general_purpose::STANDARD.encode(body_bytes);
        let mut input = json!({
            "body_base64": body_b64,
        });
        if self.allow_raw_credential {
            input["token"] = json!(auth.token.expose_secret());
        }
        let out = self
            .compiled
            .call_hook(ProviderWasmHook::SignRequest, &input, &self.policy)
            .map_err(|e| {
                ProviderError::new(
                    self.policy.provider_id.clone(),
                    ProviderErrorKind::Protocol,
                    format!("wasm sign_request failed: {e}"),
                )
            })?;
        let signed: WasmSignedRequest = serde_json::from_value(out).map_err(|e| {
            ProviderError::new(
                self.policy.provider_id.clone(),
                ProviderErrorKind::Protocol,
                format!("invalid wasm sign_request output: {e}"),
            )
        })?;
        for (k, v) in signed.headers {
            req = req.header(k, v);
        }
        Ok(req)
    }
}

struct WasmStreamTransformer {
    compiled: Arc<CompiledWasmProvider>,
    policy: ProviderSandboxPolicy,
    /// Reused WASM instance across all SSE chunks in one stream (zero per-chunk instantiation).
    session: Mutex<Option<WasmProviderSession>>,
}

impl StreamTransformer for WasmStreamTransformer {
    fn transform_event(
        &self,
        event_type: Option<&str>,
        data: &str,
    ) -> Result<TransformedFrame, ProviderError> {
        let mut guard = self.session.lock().unwrap_or_else(|e| e.into_inner());
        if guard.is_none() {
            let sess = self.compiled.open_session(&self.policy).map_err(|e| {
                ProviderError::new(
                    self.policy.provider_id.clone(),
                    ProviderErrorKind::Protocol,
                    format!("wasm stream session init failed: {e}"),
                )
            })?;
            *guard = Some(sess);
        }
        let sess = guard.as_mut().ok_or_else(|| {
            ProviderError::new(
                self.policy.provider_id.clone(),
                ProviderErrorKind::Protocol,
                "wasm stream session was not initialized",
            )
        })?;
        let out = sess
            .call_hook(
                ProviderWasmHook::TransformEvent,
                &json!({
                    "event_type": event_type,
                    "data": data,
                }),
            )
            .map_err(|e| {
                ProviderError::new(
                    self.policy.provider_id.clone(),
                    ProviderErrorKind::Protocol,
                    format!("wasm transform_event failed: {e}"),
                )
            })?;
        let frame: WasmTransformedFrame = serde_json::from_value(out).map_err(|e| {
            ProviderError::new(
                self.policy.provider_id.clone(),
                ProviderErrorKind::Protocol,
                format!("invalid wasm transform_event output: {e}"),
            )
        })?;
        Ok(match frame {
            WasmTransformedFrame::Delta { data } => TransformedFrame::Delta(data),
            WasmTransformedFrame::Skip => TransformedFrame::Skip,
            WasmTransformedFrame::Terminal {
                first_token_duration_ms,
                total_duration_ms,
                server_duration_ms,
            } => TransformedFrame::Terminal(StreamMetrics {
                first_token_duration_ms,
                total_duration_ms,
                server_duration_ms,
            }),
            WasmTransformedFrame::UpstreamFault {
                status_code,
                message,
            } => TransformedFrame::UpstreamFault(ProviderFault {
                status_code,
                message,
            }),
        })
    }
}

fn now_unix_s() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;
    use nuo_model_routing::auth::{CallbackOutcome, CallbackServer};

    fn browser_provider() -> DeclarativePluginOAuthProvider {
        let manifest: nuo_protocol::ProviderPluginManifest = toml::from_str(include_str!(
            "../../../tests/fixtures/providers/chatgpt-plan/provider.toml"
        ))
        .unwrap();
        DeclarativePluginOAuthProvider::new(
            manifest.id,
            manifest.auth.oauth.unwrap(),
            manifest.user_agent,
        )
    }

    #[test]
    fn pkce_callback_uses_the_registered_loopback_address() {
        let mut provider = browser_provider();
        let cfg = provider.config();
        assert_eq!(cfg.port_mode, PortMode::Fixed(1455));
        assert_eq!(cfg.oauth_port, 1455);
        assert_eq!(cfg.oauth_host, "127.0.0.1");
        assert_eq!(cfg.oauth_path, "/auth/callback");
        assert_eq!(
            cfg.redirect_uri(None),
            "http://localhost:1455/auth/callback"
        );
        provider.spec.redirect_uri = Some("http://[::1]:4001/return".into());
        let cfg = provider.config();
        assert_eq!(cfg.oauth_host, "::1");
        assert_eq!(cfg.port_mode, PortMode::Fixed(4001));
        assert_eq!(cfg.oauth_path, "/return");
    }

    #[test]
    fn pkce_callback_rejects_unsafe_or_ambiguous_registration() {
        let mut provider = browser_provider();
        for raw in [
            "https://localhost:1455/auth",
            "http://localhost:0/auth",
            "http://localhost/auth",
            "http://localhost:1455",
            "http://localhost.example.org:1455/auth",
            "http://0.0.0.0:1455/auth",
            "http://[::]:1455/auth",
            "http://user@127.0.0.1:1455/auth",
            "http://127.0.0.1:1455/auth?x=1",
            "http://localhost:1455/auth#fragment",
            "http://localhost:1455/../auth",
            "http://localhost:1455/%2e%2e/auth",
        ] {
            provider.spec.redirect_uri = Some(raw.into());
            assert!(provider.config().effective_default_login_method().is_none());
        }
        provider.spec.redirect_uri = None;
        provider
            .spec
            .extra_authorize_params
            .insert("redirect_uri".into(), "https://example.org/".into());
        assert!(provider.config().effective_default_login_method().is_none());
        provider.spec.extra_authorize_params.clear();
        provider
            .spec
            .extra_token_params
            .insert("redirect_uri".into(), "https://example.org/".into());
        assert!(provider.config().effective_default_login_method().is_none());
    }

    #[tokio::test]
    async fn pkce_callback_preserves_dynamic_binding_without_an_override() {
        let mut provider = browser_provider();
        provider.spec.redirect_uri = None;
        let cfg = provider.config();
        assert_eq!(cfg.port_mode, PortMode::Dynamic);
        let server = CallbackServer::start_for(&cfg).await.unwrap();
        let port = server.bound_port();
        assert_ne!(port, 0);
        assert_eq!(
            cfg.redirect_uri(Some(port)),
            format!("http://127.0.0.1:{port}/callback")
        );
    }

    #[tokio::test]
    async fn pkce_callback_refuses_a_busy_port_and_accepts_the_declared_path() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        // Preserve the fixture's registered host and path without depending on
        // the availability of a real provider's well-known callback port.
        let guard = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = guard.local_addr().unwrap().port();
        let mut provider = browser_provider();
        let uri = format!("http://localhost:{port}/auth/callback");
        provider.spec.redirect_uri = Some(uri.clone());
        let cfg = provider.config();
        assert!(
            CallbackServer::start_for(&cfg)
                .await
                .is_err_and(|e| e.kind() == std::io::ErrorKind::AddrInUse)
        );
        drop(guard);
        let server = CallbackServer::start_for(&cfg).await.unwrap();
        assert_eq!(server.bound_port(), port);
        assert_eq!(cfg.redirect_uri(Some(server.bound_port())), uri);
        let outcome = server.wait_for_code("sample".into());
        let callback = async |path: &str| {
            let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
                .await
                .unwrap();
            let request = format!(
                "GET {path}?code=example&state=sample HTTP/1.1\r\nHost: localhost:{port}\r\nConnection: close\r\n\r\n"
            );
            stream.write_all(request.as_bytes()).await.unwrap();
            let mut response = String::new();
            stream.read_to_string(&mut response).await.unwrap();
            response
        };
        tokio::time::timeout(Duration::from_secs(3), async {
            assert!(callback("/callback").await.starts_with("HTTP/1.1 404"));
            assert!(callback("/auth/callback").await.starts_with("HTTP/1.1 200"));
            assert!(
                matches!(outcome.await.unwrap(), CallbackOutcome::Code(code) if code == "example")
            );
        })
        .await
        .unwrap();
    }

    #[test]
    #[ignore = "requires NUO_TEST_PROVIDER_PACKAGE"]
    fn source_guests_open_in_server_sandbox() {
        let package = std::path::PathBuf::from(
            std::env::var_os("NUO_TEST_PROVIDER_PACKAGE").expect("set NUO_TEST_PROVIDER_PACKAGE"),
        );
        let id = package.file_name().unwrap().to_str().unwrap();
        check_guest(&package, id);
    }

    #[test]
    #[ignore = "requires bash tests/fixtures/providers/build-wasm.sh"]
    fn regression_guests_open_in_server_sandbox() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        check_guests(
            &root.join("tests/fixtures/providers"),
            &root.join("target/fixture-wasm"),
        );
    }

    fn check_guests(root: &std::path::Path, modules: &std::path::Path) {
        let data = tempfile::tempdir().unwrap();
        let mut count = 0;
        for item in std::fs::read_dir(root).unwrap() {
            let dir = item.unwrap().path();
            if !dir.join("wasm/Cargo.toml").exists() {
                continue;
            }
            let id = dir.file_name().unwrap().to_str().unwrap();
            let package = data.path().join(id);
            std::fs::create_dir(&package).unwrap();
            std::fs::copy(dir.join("provider.toml"), package.join("provider.toml")).unwrap();
            std::fs::copy(
                modules.join(format!("{id}.wasm")),
                package.join("plugin.wasm"),
            )
            .unwrap();
            check_guest(&package, id);
            count += 1;
        }
        assert!(count > 0 && data.path().join("antigravity/plugin.wasm").exists());
    }

    fn check_guest(package: &std::path::Path, id: &str) {
        let plugin = crate::provider_plugins::load_plugin_package(package, id).unwrap();
        let compiled = compile_provider_plugin(&plugin).unwrap();
        let policy = sandbox_policy_for(&plugin, None, None);
        let mut session = compiled.open_session(&policy).unwrap();
        if id == "antigravity" {
            let result = session
                .call_hook(ProviderWasmHook::TransformEvent, &json!({"data":"[DONE]"}))
                .unwrap();
            assert_eq!(result["kind"], "terminal");
        }
    }

    /// The state scope has three dimensions and every one of them is load-bearing:
    /// the surface, the connection (two connections to one surface serve different
    /// accounts), and the conversation. A scope-less call gets no binding at all
    /// rather than a blank one.
    /// A store that records nothing: the test asserts on the scope, and touching
    /// the global persistence handle here would race every other test that reads
    /// the process-wide paths.
    struct NoopStore;

    impl nuo_protocol::ProviderStateStore for NoopStore {
        fn get(&self, _scope: &ProviderStateScope, _key: &str) -> Option<String> {
            None
        }
        fn set(&self, _scope: &ProviderStateScope, _key: &str, _value: &str) -> Result<(), String> {
            Ok(())
        }
    }

    #[test]
    fn plugin_state_scope_carries_all_three_dimensions() {
        let store = || -> Arc<dyn nuo_protocol::ProviderStateStore> { Arc::new(NoopStore) };

        let binding = plugin_state_binding("antigravity", "work", Some("th_1"), store())
            .expect("a conversation gets a scope");
        assert_eq!(binding.scope.provider_id, "antigravity");
        assert_eq!(binding.scope.connection, "work");
        assert_eq!(binding.scope.thread, "th_1");

        let other_account =
            plugin_state_binding("antigravity", "personal", Some("th_1"), store()).unwrap();
        assert_ne!(
            binding.scope.connection, other_account.scope.connection,
            "the same conversation on another connection is a different scope"
        );

        assert!(
            plugin_state_binding("antigravity", "work", None, store()).is_none(),
            "no conversation means no scope"
        );
        assert!(
            plugin_state_binding("antigravity", "work", Some("   "), store()).is_none(),
            "a blank conversation id is not a conversation"
        );
    }
}
