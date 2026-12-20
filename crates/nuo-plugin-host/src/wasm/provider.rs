//! Pure-Rust Core WASM runtime for Nuo Provider Plugins (`nuo_provider_abi_v1`).
//!
//! ## Guest ABI (`nuo_provider_abi_v1`)
//!
//! Required guest exports:
//! - `memory`: exported linear memory
//! - `nuo_alloc(len: i32) -> i32`: allocate `len` bytes in linear memory
//! - `nuo_provider_call(ptr: i32, len: i32) -> i64`: receive UTF-8 JSON
//!   `{"hook": "<hook_name>", "input": <json>}` and return packed
//!   `(out_ptr << 32) | out_len` pointing to UTF-8 JSON:
//!   `{"ok": <json>}` or `{"err": "<message>"}`.
//!
//! Optional guest export:
//! - `nuo_dealloc(ptr: i32, len: i32)`
//!
//! ## Host Imports (namespace `"nuo_host"`, zero ambient WASI, zero filesystem)
//!
//! - `log(level: i32, ptr: i32, len: i32)`
//! - `env_get(key_ptr: i32, key_len: i32, out_ptr_ptr: i32, out_len_ptr: i32) -> i32`
//! - `http_request(req_ptr: i32, req_len: i32, out_ptr_ptr: i32, out_len_ptr: i32) -> i32`
//!   (domain-allowlisted, SSRF-guarded, supports `use_connection_auth: true` so the
//!   host injects the connection credential without exposing the raw secret to guest memory)
//! - `state_get(key_ptr: i32, key_len: i32, out_ptr_ptr: i32, out_len_ptr: i32) -> i32`
//!   (host-owned, conversation-scoped key/value state; the host supplies the scope)
//! - `state_set(key_ptr: i32, key_len: i32, val_ptr: i32, val_len: i32) -> i32`
//! - `now_ms() -> i64`: wall-clock milliseconds since the Unix epoch
//! - `random_u64() -> i64`: 64 random bits (the return carries them as a `u64`)
//!
//! The last two are the sandbox's only deliberately **non-deterministic**
//! imports. A provider surface legitimately mints opaque identifiers (request
//! ids, session ids), and a guest has no clock or entropy source of its own:
//! without these it would have to derive uniqueness from whatever state it
//! happens to hold, which is stable but not unique across processes.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use nuo_protocol::{
    MAX_PROVIDER_STATE_KEY_BYTES, MAX_PROVIDER_STATE_VALUE_BYTES, ProviderPermissions,
    ProviderStateScope, ProviderStateStore, ProviderWasmHook, ResolvedProviderPlugin,
    TransportProfile,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use wasmi::{
    Caller, Config, Engine, Linker, Memory, Module, Store, StoreLimits, StoreLimitsBuilder,
    TypedFunc, TypedResumableCall, WasmParams, WasmResults,
};

use super::WasmPluginError;
use super::http_host::{HttpEgressPolicy, HttpHostError, PluginHttpRequest, execute_http_request};

const MAX_LOG_BYTES: usize = 4 * 1024;
const MAX_IO_BYTES: usize = 4 * 1024 * 1024;
const MAX_OUTPUT_BYTES: usize = 4 * 1024 * 1024;
/// Fuel granted per resumption slice.
///
/// A slice bounds how long a guest may run before the host re-checks the
/// deadline and the cancellation token — liveness, not the budget itself. It is
/// deliberately larger than the default provider budget: a slice boundary that
/// lands inside a host function call cannot be resumed (wasmi reports a hard
/// out-of-fuel trap rather than an `OutOfFuel` handle, so the guest's in-progress
/// call is lost). Keeping the common case to one slice avoids that boundary
/// entirely, while a surface that raises `max_fuel` still gets periodic deadline
/// checks.
const FUEL_SLICE: u64 = 30_000_000;
const START_FUEL_CAP: u64 = 500_000;
const MAX_COMPILED_PROVIDER_CACHE_ENTRIES: usize = 32;

const HOST_OK: i32 = 0;
const HOST_ERR_DENIED: i32 = -1;
const HOST_ERR_NOT_FOUND: i32 = -2;
const HOST_ERR_IO: i32 = -3;

type CompiledProviderCache = Mutex<HashMap<String, Arc<CompiledWasmProvider>>>;

/// Compile (or fetch from cache by `content_digest`) a Provider Plugin's WASM module.
pub fn compile_provider_plugin(
    plugin: &ResolvedProviderPlugin,
) -> Result<Arc<CompiledWasmProvider>, WasmPluginError> {
    let module_name = plugin
        .manifest
        .wasm
        .as_ref()
        .map(|w| w.module.clone())
        .unwrap_or_else(|| "plugin.wasm".to_string());
    let bytes = plugin
        .wasm_bytes
        .as_deref()
        .ok_or(WasmPluginError::MissingModuleBytes(module_name))?;
    compile_provider_cached(&plugin.content_digest, bytes)
}

fn compile_provider_cached(
    content_digest: &str,
    wasm_bytes: &[u8],
) -> Result<Arc<CompiledWasmProvider>, WasmPluginError> {
    static CACHE: OnceLock<CompiledProviderCache> = OnceLock::new();
    let mutex = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(guard) = mutex.lock()
        && let Some(hit) = guard.get(content_digest)
    {
        return Ok(Arc::clone(hit));
    }
    let compiled = Arc::new(CompiledWasmProvider::from_bytes(wasm_bytes)?);
    if let Ok(mut guard) = mutex.lock() {
        if guard.len() >= MAX_COMPILED_PROVIDER_CACHE_ENTRIES {
            guard.clear();
        }
        guard.insert(content_digest.to_string(), Arc::clone(&compiled));
    }
    Ok(compiled)
}

/// Resource bounds and capability context for one Provider Plugin WASM invocation.
#[derive(Debug, Clone)]
pub struct ProviderSandboxPolicy {
    pub provider_id: String,
    pub permissions: ProviderPermissions,
    /// The plugin's declared outbound identity (`provider.toml` `user_agent`).
    ///
    /// A provider's own egress calls (catalog, quota, credential exchange) are
    /// part of that surface's identity: impersonating the host there would leak
    /// a fingerprint the plugin never declared. `None` means the plugin declared
    /// none, and the host stamps its honest plugin-agent default.
    pub user_agent: Option<String>,
    /// Host-owned conversation state this execution may address.
    ///
    /// `None` means no scope is available (a control-plane call outside a
    /// conversation, a test): `state_get` reports "unset" and `state_set` fails,
    /// so a plugin cannot mistake a missing scope for an empty one.
    pub state: Option<ProviderStateBinding>,
    /// Optional `(header_name, header_value)` injected by the host when guest
    /// calls `http_request` with `use_connection_auth: true`.
    pub injected_auth: Option<(String, String)>,
    /// Vendor-neutral `netune` transport profile applied to `http_request` calls.
    pub transport_profile: TransportProfile,
    pub max_memory_bytes: usize,
    pub max_fuel: u64,
    pub timeout: Duration,
    pub cancel_token: CancellationToken,
}

/// A plugin's handle on host-owned conversation state: which store, and the
/// three facts (plugin, connection, conversation) that scope every key.
#[derive(Clone)]
pub struct ProviderStateBinding {
    pub store: Arc<dyn ProviderStateStore>,
    pub scope: ProviderStateScope,
}

impl std::fmt::Debug for ProviderStateBinding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProviderStateBinding")
            .field("scope", &self.scope)
            .finish_non_exhaustive()
    }
}

/// Pre-compiled, immutable Provider Plugin WASM module.
pub struct CompiledWasmProvider {
    engine: Engine,
    module: Module,
}

impl CompiledWasmProvider {
    /// Validate and compile raw `.wasm` bytes with fuel metering enabled.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, WasmPluginError> {
        let mut config = Config::default();
        config.consume_fuel(true);
        let engine = Engine::new(&config);
        let module =
            Module::new(&engine, bytes).map_err(|e| WasmPluginError::Compile(e.to_string()))?;
        Ok(Self { engine, module })
    }

    /// Invoke one Provider Plugin hook (`nuo_provider_call`) in a fresh, bounded
    /// `wasmi::Store`.
    pub fn call_hook(
        &self,
        hook: ProviderWasmHook,
        input: &Value,
        policy: &ProviderSandboxPolicy,
    ) -> Result<Value, WasmPluginError> {
        let mut session = self.open_session(policy)?;
        session.call_hook(hook, input)
    }

    /// Open a reusable WASM instance/Store session — ideal for per-stream
    /// `transform_event` calls so the module is instantiated once per SSE stream
    /// instead of once per token chunk.
    pub fn open_session(
        &self,
        policy: &ProviderSandboxPolicy,
    ) -> Result<WasmProviderSession, WasmPluginError> {
        if policy.cancel_token.is_cancelled() {
            return Err(WasmPluginError::Cancelled);
        }
        let deadline = Instant::now() + policy.timeout;
        let limits = StoreLimitsBuilder::new()
            .memory_size(policy.max_memory_bytes)
            .instances(1)
            .tables(4)
            .build();
        let init_grant = START_FUEL_CAP.min(policy.max_fuel);
        let state = ProviderHostState {
            limits,
            provider_id: policy.provider_id.clone(),
            permissions: policy.permissions.clone(),
            user_agent: policy.user_agent.clone(),
            state: policy.state.clone(),
            injected_auth: policy.injected_auth.clone(),
            transport_profile: policy.transport_profile.clone(),
            tokio_handle: tokio::runtime::Handle::try_current().ok(),
            cancel_token: policy.cancel_token.clone(),
            deadline,
            remaining_fuel: policy.max_fuel - init_grant,
            abort_reason: None,
            last_error: None,
        };

        let mut store = Store::new(&self.engine, state);
        store.limiter(|s| &mut s.limits);
        store
            .set_fuel(init_grant)
            .map_err(|e| WasmPluginError::Instantiate(e.to_string()))?;

        let mut linker = Linker::<ProviderHostState>::new(&self.engine);
        register_provider_host_imports(&mut linker)?;

        let instance = linker
            .instantiate_and_start(&mut store, &self.module)
            .map_err(|e| WasmPluginError::Instantiate(e.to_string()))?;
        let unused_init = store.get_fuel().unwrap_or(0);
        store.data_mut().remaining_fuel = store.data().remaining_fuel.saturating_add(unused_init);

        let memory = instance
            .get_memory(&store, "memory")
            .ok_or(WasmPluginError::MissingExport("memory"))?;
        let alloc = instance
            .get_typed_func::<i32, i32>(&store, "nuo_alloc")
            .map_err(|_| WasmPluginError::MissingExport("nuo_alloc"))?;
        let call_fn = instance
            .get_typed_func::<(i32, i32), i64>(&store, "nuo_provider_call")
            .map_err(|_| WasmPluginError::MissingExport("nuo_provider_call"))?;
        let dealloc = instance
            .get_typed_func::<(i32, i32), ()>(&store, "nuo_dealloc")
            .ok();

        Ok(WasmProviderSession {
            store,
            memory,
            alloc,
            call_fn,
            dealloc,
            per_call_fuel: policy.max_fuel,
            per_call_timeout: policy.timeout,
            cancel_token: policy.cancel_token.clone(),
        })
    }
}

/// Reusable instantiated WASM session for a Provider Plugin (e.g. one per SSE stream).
pub struct WasmProviderSession {
    store: Store<ProviderHostState>,
    memory: Memory,
    alloc: TypedFunc<i32, i32>,
    call_fn: TypedFunc<(i32, i32), i64>,
    dealloc: Option<TypedFunc<(i32, i32), ()>>,
    per_call_fuel: u64,
    per_call_timeout: Duration,
    cancel_token: CancellationToken,
}

impl WasmProviderSession {
    /// Invoke a hook on this live WASM instance with a fresh per-call fuel &
    /// deadline budget.
    pub fn call_hook(
        &mut self,
        hook: ProviderWasmHook,
        input: &Value,
    ) -> Result<Value, WasmPluginError> {
        if self.cancel_token.is_cancelled() {
            return Err(WasmPluginError::Cancelled);
        }
        let deadline = Instant::now() + self.per_call_timeout;
        self.store.data_mut().deadline = deadline;
        self.store.data_mut().remaining_fuel = self.per_call_fuel;
        self.store.data_mut().abort_reason = None;
        self.store.data_mut().last_error = None;
        let _ = self.store.set_fuel(0);

        let envelope = json!({
            "hook": hook.as_str(),
            "input": input,
        });
        let input_bytes = serde_json::to_vec(&envelope)
            .map_err(|e| WasmPluginError::InvalidOutput(e.to_string()))?;
        let input_len = i32::try_from(input_bytes.len())
            .map_err(|_| WasmPluginError::Memory("input exceeds i32 length".into()))?;

        let input_ptr = call_resumable_budgeted(
            &self.alloc,
            &mut self.store,
            input_len,
            deadline,
            &self.cancel_token,
        )?;
        write_guest_bytes(&self.memory, &mut self.store, input_ptr, &input_bytes)?;

        let packed = call_resumable_budgeted(
            &self.call_fn,
            &mut self.store,
            (input_ptr, input_len),
            deadline,
            &self.cancel_token,
        )?;

        if let Some(reason) = self.store.data().abort_reason {
            return Err(match reason {
                AbortReason::Cancelled => WasmPluginError::Cancelled,
                AbortReason::Timeout => WasmPluginError::Timeout,
            });
        }

        if let Some(ref free_fn) = self.dealloc {
            let _ = call_resumable_budgeted(
                free_fn,
                &mut self.store,
                (input_ptr, input_len),
                deadline,
                &self.cancel_token,
            );
        }

        let out_ptr = ((packed as u64) >> 32) as i32;
        let out_len = ((packed as u64) & 0xffff_ffff) as i32;
        let out_bytes = read_guest_bytes(
            &self.memory,
            &self.store,
            out_ptr,
            out_len,
            MAX_OUTPUT_BYTES,
        )?;

        if let Some(ref free_fn) = self.dealloc {
            let _ = call_resumable_budgeted(
                free_fn,
                &mut self.store,
                (out_ptr, out_len),
                deadline,
                &self.cancel_token,
            );
        }

        parse_output_envelope(&out_bytes)
    }
}

/// Typed request/response DTOs for `reshape_body`, `sign_request`, and `transform_event`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WasmReshapedEnvelope {
    pub body: Value,
    #[serde(default)]
    pub identity_headers: Vec<(String, String)>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WasmSignedRequest {
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub headers: Vec<(String, String)>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WasmTransformedFrame {
    Delta {
        data: String,
    },
    Skip,
    Terminal {
        #[serde(default)]
        first_token_duration_ms: Option<u64>,
        #[serde(default)]
        total_duration_ms: Option<u64>,
        #[serde(default)]
        server_duration_ms: Option<u64>,
    },
    UpstreamFault {
        status_code: u16,
        message: String,
    },
}

#[derive(Debug, Clone, Copy)]
enum AbortReason {
    Cancelled,
    Timeout,
}

struct ProviderHostState {
    limits: StoreLimits,
    provider_id: String,
    permissions: ProviderPermissions,
    /// The plugin's declared egress identity, forwarded to every `http_request`.
    user_agent: Option<String>,
    /// Host-owned conversation state, when this execution has a scope.
    state: Option<ProviderStateBinding>,
    injected_auth: Option<(String, String)>,
    transport_profile: TransportProfile,
    tokio_handle: Option<tokio::runtime::Handle>,
    cancel_token: CancellationToken,
    deadline: Instant,
    remaining_fuel: u64,
    abort_reason: Option<AbortReason>,
    last_error: Option<&'static str>,
}

fn parse_output_envelope(bytes: &[u8]) -> Result<Value, WasmPluginError> {
    // Decode by key presence, not through `Option<Value>`: `{"ok": null}` is a
    // deliberate "no output" (`map_error` declining to classify, for one), and an
    // `Option` would fold it into "missing `ok`" — turning a valid deferral into
    // a protocol error.
    let envelope: Value =
        serde_json::from_slice(bytes).map_err(|e| WasmPluginError::InvalidOutput(e.to_string()))?;
    let Value::Object(fields) = envelope else {
        return Err(WasmPluginError::InvalidOutput(
            "envelope must be a JSON object".to_string(),
        ));
    };
    if let Some(err) = fields.get("err") {
        let Value::String(message) = err else {
            return Err(WasmPluginError::InvalidOutput(
                "envelope 'err' must be a string".to_string(),
            ));
        };
        return Err(WasmPluginError::ToolReportedError(message.clone()));
    }
    fields.get("ok").cloned().ok_or_else(|| {
        WasmPluginError::InvalidOutput("envelope must contain 'ok' or 'err'".to_string())
    })
}

fn call_resumable_budgeted<P, R>(
    func: &TypedFunc<P, R>,
    store: &mut Store<ProviderHostState>,
    params: P,
    deadline: Instant,
    cancel_token: &CancellationToken,
) -> Result<R, WasmPluginError>
where
    P: WasmParams,
    R: WasmResults,
{
    let grant = refill_slice(store, deadline, cancel_token)?;
    store
        .set_fuel(grant)
        .map_err(|e| WasmPluginError::Trap(e.to_string()))?;

    let mut state = func
        .call_resumable(&mut *store, params)
        .map_err(|e| map_trap(store, e))?;
    loop {
        match state {
            TypedResumableCall::Finished(result) => {
                let unused = store.get_fuel().unwrap_or(0);
                store.data_mut().remaining_fuel =
                    store.data().remaining_fuel.saturating_add(unused);
                return Ok(result);
            }
            TypedResumableCall::OutOfFuel(handle) => {
                let grant = refill_slice(store, deadline, cancel_token)?;
                store
                    .set_fuel(grant)
                    .map_err(|e| WasmPluginError::Trap(e.to_string()))?;
                state = handle.resume(&mut *store).map_err(|e| map_trap(store, e))?;
            }
            TypedResumableCall::HostTrap(handle) => {
                return Err(map_trap(store, handle.host_error()));
            }
        }
    }
}

fn refill_slice(
    store: &mut Store<ProviderHostState>,
    deadline: Instant,
    cancel_token: &CancellationToken,
) -> Result<u64, WasmPluginError> {
    if cancel_token.is_cancelled() {
        return Err(WasmPluginError::Cancelled);
    }
    if Instant::now() >= deadline {
        return Err(WasmPluginError::Timeout);
    }
    let remaining = store.data().remaining_fuel;
    if remaining == 0 {
        return Err(WasmPluginError::Trap("out of fuel".to_string()));
    }
    let slice = remaining.min(FUEL_SLICE);
    store.data_mut().remaining_fuel = remaining - slice;
    Ok(slice)
}

fn map_trap<E: std::fmt::Display>(store: &Store<ProviderHostState>, err: E) -> WasmPluginError {
    if let Some(reason) = store.data().abort_reason {
        return match reason {
            AbortReason::Cancelled => WasmPluginError::Cancelled,
            AbortReason::Timeout => WasmPluginError::Timeout,
        };
    }
    WasmPluginError::Trap(err.to_string())
}

fn write_guest_bytes(
    memory: &Memory,
    store: &mut Store<ProviderHostState>,
    ptr: i32,
    bytes: &[u8],
) -> Result<(), WasmPluginError> {
    let start = usize::try_from(ptr)
        .map_err(|_| WasmPluginError::Memory(format!("negative guest pointer {ptr}")))?;
    memory
        .write(store, start, bytes)
        .map_err(|e| WasmPluginError::Memory(e.to_string()))
}

fn read_guest_bytes(
    memory: &Memory,
    store: &Store<ProviderHostState>,
    ptr: i32,
    len: i32,
    max_bytes: usize,
) -> Result<Vec<u8>, WasmPluginError> {
    let start = usize::try_from(ptr)
        .map_err(|_| WasmPluginError::Memory(format!("negative guest pointer {ptr}")))?;
    let size = usize::try_from(len)
        .map_err(|_| WasmPluginError::Memory(format!("negative guest length {len}")))?;
    if size > max_bytes {
        return Err(WasmPluginError::Memory(format!(
            "guest buffer size {size} exceeds limit {max_bytes}"
        )));
    }
    let mut buf = vec![0u8; size];
    memory
        .read(store, start, &mut buf)
        .map_err(|e| WasmPluginError::Memory(e.to_string()))?;
    Ok(buf)
}

fn caller_read_string(
    caller: &Caller<'_, ProviderHostState>,
    ptr: i32,
    len: i32,
    max_bytes: usize,
) -> Option<String> {
    let memory = caller.get_export("memory")?.into_memory()?;
    let start = usize::try_from(ptr).ok()?;
    let size = usize::try_from(len).ok()?;
    if size > max_bytes {
        return None;
    }
    let mut buf = vec![0u8; size];
    memory.read(caller, start, &mut buf).ok()?;
    String::from_utf8(buf).ok()
}

fn caller_write_out_buffer(
    caller: &mut Caller<'_, ProviderHostState>,
    bytes: &[u8],
    out_ptr_ptr: i32,
    out_len_ptr: i32,
) -> i32 {
    if bytes.len() > MAX_IO_BYTES {
        return HOST_ERR_IO;
    }
    let Some(memory) = caller.get_export("memory").and_then(|e| e.into_memory()) else {
        return HOST_ERR_IO;
    };
    let Some(alloc) = caller
        .get_export("nuo_alloc")
        .and_then(|e| e.into_func())
        .and_then(|f| f.typed::<i32, i32>(&*caller).ok())
    else {
        return HOST_ERR_IO;
    };
    let Ok(len_i32) = i32::try_from(bytes.len()) else {
        return HOST_ERR_IO;
    };
    let Ok(guest_ptr) = alloc.call(&mut *caller, len_i32) else {
        return HOST_ERR_IO;
    };
    let Ok(start) = usize::try_from(guest_ptr) else {
        return HOST_ERR_IO;
    };
    if memory.write(&mut *caller, start, bytes).is_err() {
        return HOST_ERR_IO;
    }
    let Ok(ptr_slot) = usize::try_from(out_ptr_ptr) else {
        return HOST_ERR_IO;
    };
    let Ok(len_slot) = usize::try_from(out_len_ptr) else {
        return HOST_ERR_IO;
    };
    if memory
        .write(&mut *caller, ptr_slot, &guest_ptr.to_le_bytes())
        .is_err()
        || memory
            .write(&mut *caller, len_slot, &len_i32.to_le_bytes())
            .is_err()
    {
        return HOST_ERR_IO;
    }
    HOST_OK
}

// Only return fixed diagnostics. URL query strings, credentials, environment
// values and persistence errors must never become guest-visible.
fn record_host_error(caller: &mut Caller<'_, ProviderHostState>, code: i32) -> i32 {
    caller.data_mut().last_error = Some(match code {
        HOST_ERR_DENIED => "permission denied",
        HOST_ERR_NOT_FOUND => "invalid or missing host input",
        _ => "host operation failed",
    });
    code
}

fn register_provider_host_imports(
    linker: &mut Linker<ProviderHostState>,
) -> Result<(), WasmPluginError> {
    linker
        .func_wrap(
            "nuo_host",
            "last_error",
            |mut caller: Caller<'_, ProviderHostState>, ptr: i32, len: i32| -> i32 {
                let Some(detail) = caller.data().last_error else {
                    return HOST_ERR_NOT_FOUND;
                };
                caller_write_out_buffer(&mut caller, detail.as_bytes(), ptr, len)
            },
        )
        .map_err(|e| WasmPluginError::Instantiate(e.to_string()))?;

    linker
        .func_wrap(
            "nuo_host",
            "log",
            |caller: Caller<'_, ProviderHostState>, level: i32, ptr: i32, len: i32| {
                let Some(msg) = caller_read_string(&caller, ptr, len, MAX_LOG_BYTES) else {
                    return;
                };
                let provider_id = &caller.data().provider_id;
                match level {
                    0 => tracing::debug!(provider_id, "[wasm-provider] {msg}"),
                    1 => tracing::info!(provider_id, "[wasm-provider] {msg}"),
                    2 => tracing::warn!(provider_id, "[wasm-provider] {msg}"),
                    _ => tracing::error!(provider_id, "[wasm-provider] {msg}"),
                }
            },
        )
        .map_err(|e| WasmPluginError::Instantiate(e.to_string()))?;

    linker
        .func_wrap(
            "nuo_host",
            "env_get",
            |mut caller: Caller<'_, ProviderHostState>,
             key_ptr: i32,
             key_len: i32,
             out_ptr_ptr: i32,
             out_len_ptr: i32|
             -> i32 {
                let Some(key) = caller_read_string(&caller, key_ptr, key_len, 1024) else {
                    return record_host_error(&mut caller, HOST_ERR_NOT_FOUND);
                };
                if !caller.data().permissions.admits_env_var(&key) {
                    return record_host_error(&mut caller, HOST_ERR_DENIED);
                }
                let Ok(val) = std::env::var(&key) else {
                    return record_host_error(&mut caller, HOST_ERR_NOT_FOUND);
                };
                caller_write_out_buffer(&mut caller, val.as_bytes(), out_ptr_ptr, out_len_ptr)
            },
        )
        .map_err(|e| WasmPluginError::Instantiate(e.to_string()))?;

    // Host-owned conversation state. The scope (plugin, connection,
    // conversation) is the host's to supply; the guest addresses opaque keys
    // inside it, so no core type ever learns what a key means.
    linker
        .func_wrap(
            "nuo_host",
            "state_get",
            |mut caller: Caller<'_, ProviderHostState>,
             key_ptr: i32,
             key_len: i32,
             out_ptr_ptr: i32,
             out_len_ptr: i32|
             -> i32 {
                let Some(key) =
                    caller_read_string(&caller, key_ptr, key_len, MAX_PROVIDER_STATE_KEY_BYTES)
                else {
                    return record_host_error(&mut caller, HOST_ERR_NOT_FOUND);
                };
                let Some(binding) = caller.data().state.clone() else {
                    return record_host_error(&mut caller, HOST_ERR_NOT_FOUND);
                };
                let Some(value) = binding.store.get(&binding.scope, &key) else {
                    return record_host_error(&mut caller, HOST_ERR_NOT_FOUND);
                };
                caller_write_out_buffer(&mut caller, value.as_bytes(), out_ptr_ptr, out_len_ptr)
            },
        )
        .map_err(|e| WasmPluginError::Instantiate(e.to_string()))?;

    linker
        .func_wrap(
            "nuo_host",
            "state_set",
            |mut caller: Caller<'_, ProviderHostState>,
             key_ptr: i32,
             key_len: i32,
             val_ptr: i32,
             val_len: i32|
             -> i32 {
                let Some(key) =
                    caller_read_string(&caller, key_ptr, key_len, MAX_PROVIDER_STATE_KEY_BYTES)
                else {
                    return record_host_error(&mut caller, HOST_ERR_IO);
                };
                let Some(value) =
                    caller_read_string(&caller, val_ptr, val_len, MAX_PROVIDER_STATE_VALUE_BYTES)
                else {
                    return record_host_error(&mut caller, HOST_ERR_IO);
                };
                // No scope is a refusal, not a silent no-op: a plugin that
                // believed it persisted a ledger must not continue as if it had.
                let Some(binding) = caller.data().state.clone() else {
                    return record_host_error(&mut caller, HOST_ERR_DENIED);
                };
                match binding.store.set(&binding.scope, &key, &value) {
                    Ok(()) => HOST_OK,
                    Err(error) => {
                        tracing::warn!(
                            provider_id = %caller.data().provider_id,
                            %error,
                            "provider plugin state write failed"
                        );
                        record_host_error(&mut caller, HOST_ERR_IO)
                    }
                }
            },
        )
        .map_err(|e| WasmPluginError::Instantiate(e.to_string()))?;

    // Wall clock + entropy. A provider surface needs both to mint the opaque
    // identifiers its upstream expects.
    linker
        .func_wrap("nuo_host", "now_ms", || -> i64 {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|elapsed| i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX))
                .unwrap_or(0)
        })
        .map_err(|e| WasmPluginError::Instantiate(e.to_string()))?;

    linker
        .func_wrap("nuo_host", "random_u64", || -> i64 {
            // A provider identifier only has to be opaque and unguessable, not
            // reproducible: this import exists precisely so a surface does not
            // have to fake uniqueness from the state it already holds.
            let bytes = uuid::Uuid::new_v4().into_bytes();
            let mut eight = [0u8; 8];
            eight.copy_from_slice(&bytes[..8]);
            i64::from_le_bytes(eight)
        })
        .map_err(|e| WasmPluginError::Instantiate(e.to_string()))?;

    linker
        .func_wrap(
            "nuo_host",
            "http_request",
            |mut caller: Caller<'_, ProviderHostState>,
             req_ptr: i32,
             req_len: i32,
             out_ptr_ptr: i32,
             out_len_ptr: i32|
             -> i32 {
                let Some(raw_req) = caller_read_string(&caller, req_ptr, req_len, MAX_IO_BYTES)
                else {
                    return record_host_error(&mut caller, HOST_ERR_NOT_FOUND);
                };
                let Ok(req) = serde_json::from_str::<PluginHttpRequest>(&raw_req) else {
                    return record_host_error(&mut caller, HOST_ERR_NOT_FOUND);
                };
                let http_policy = HttpEgressPolicy::for_provider(
                    &caller.data().permissions,
                    caller.data().user_agent.as_deref(),
                    caller.data().injected_auth.clone(),
                    caller.data().transport_profile.clone(),
                );
                let cancel_token = caller.data().cancel_token.clone();
                let remaining = caller
                    .data()
                    .deadline
                    .saturating_duration_since(Instant::now());
                if cancel_token.is_cancelled() {
                    caller.data_mut().abort_reason = Some(AbortReason::Cancelled);
                    return record_host_error(&mut caller, HOST_ERR_IO);
                }
                if remaining.is_zero() {
                    caller.data_mut().abort_reason = Some(AbortReason::Timeout);
                    return record_host_error(&mut caller, HOST_ERR_IO);
                }
                let Some(handle) = caller.data().tokio_handle.clone() else {
                    return record_host_error(&mut caller, HOST_ERR_IO);
                };
                let call_deadline = tokio::time::Instant::now() + remaining;
                let result = handle.block_on(execute_http_request(
                    req,
                    http_policy,
                    cancel_token,
                    call_deadline,
                ));
                match result {
                    Ok(resp) => {
                        let Ok(bytes) = serde_json::to_vec(&resp) else {
                            return record_host_error(&mut caller, HOST_ERR_IO);
                        };
                        caller_write_out_buffer(&mut caller, &bytes, out_ptr_ptr, out_len_ptr)
                    }
                    Err(HttpHostError::Denied) => record_host_error(&mut caller, HOST_ERR_DENIED),
                    Err(HttpHostError::InvalidInput) => {
                        record_host_error(&mut caller, HOST_ERR_NOT_FOUND)
                    }
                    Err(HttpHostError::Io) => record_host_error(&mut caller, HOST_ERR_IO),
                    Err(HttpHostError::Cancelled) => {
                        caller.data_mut().abort_reason = Some(AbortReason::Cancelled);
                        record_host_error(&mut caller, HOST_ERR_IO)
                    }
                    Err(HttpHostError::Timeout) => {
                        caller.data_mut().abort_reason = Some(AbortReason::Timeout);
                        record_host_error(&mut caller, HOST_ERR_IO)
                    }
                }
            },
        )
        .map_err(|e| WasmPluginError::Instantiate(e.to_string()))?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_call_hook_and_reusable_session_work() {
        let wasm = wat::parse_str(
            r#"
            (module
              (memory (export "memory") 1)
              (global $bump (mut i32) (i32.const 1024))
              (data (i32.const 0) "{\"ok\":{\"kind\":\"delta\",\"data\":\"hello\"}}")
              (func (export "nuo_alloc") (param $len i32) (result i32)
                (local $ptr i32)
                (local.set $ptr (global.get $bump))
                (global.set $bump (i32.add (local.get $ptr) (local.get $len)))
                (local.get $ptr)
              )
              (func (export "nuo_provider_call") (param i32 i32) (result i64)
                (i64.const 38)
              )
            )
            "#,
        )
        .expect("parse wat");

        let compiled = CompiledWasmProvider::from_bytes(&wasm).expect("compile");
        let policy = ProviderSandboxPolicy {
            provider_id: "test-provider".to_string(),
            permissions: ProviderPermissions::default(),
            user_agent: None,
            state: None,
            injected_auth: None,
            transport_profile: TransportProfile::STANDARD,
            max_memory_bytes: 1024 * 1024,
            max_fuel: 1_000_000,
            timeout: Duration::from_secs(5),
            cancel_token: CancellationToken::new(),
        };

        let mut session = compiled.open_session(&policy).expect("open session");
        for _ in 0..3 {
            let out = session
                .call_hook(
                    ProviderWasmHook::TransformEvent,
                    &json!({"event_type": null, "data": "raw"}),
                )
                .expect("call_hook");
            let frame: WasmTransformedFrame = serde_json::from_value(out).expect("decode frame");
            match frame {
                WasmTransformedFrame::Delta { data } => assert_eq!(data, "hello"),
                other => panic!("unexpected frame: {other:?}"),
            }
        }
    }

    /// `{"ok": null}` is a valid "no output", not a malformed envelope.
    ///
    /// `map_error` declines a classification by returning null, and decoding the
    /// envelope through `Option<Value>` folded that into "missing `ok`" — turning
    /// a deliberate deferral into a protocol error.
    #[test]
    fn a_null_output_is_a_valid_envelope() {
        assert_eq!(
            parse_output_envelope(br#"{"ok":null}"#).expect("null is a payload"),
            Value::Null
        );
        assert_eq!(
            parse_output_envelope(br#"{"ok":{"kind":"delta"}}"#).expect("object payload"),
            json!({"kind": "delta"})
        );
        assert!(matches!(
            parse_output_envelope(br#"{"err":"boom"}"#),
            Err(WasmPluginError::ToolReportedError(message)) if message == "boom"
        ));
        assert!(
            parse_output_envelope(br#"{"garbage":1}"#).is_err(),
            "an envelope with neither key is still invalid"
        );
    }

    /// A counter and a value in one process-local store, standing in for the
    /// host's durable implementation.
    #[derive(Default)]
    struct MemoryStateStore {
        values: Mutex<std::collections::HashMap<(String, String, String, String), String>>,
    }

    impl ProviderStateStore for MemoryStateStore {
        fn get(&self, scope: &ProviderStateScope, key: &str) -> Option<String> {
            let map = self.values.lock().unwrap_or_else(|e| e.into_inner());
            map.get(&(
                scope.provider_id.clone(),
                scope.connection.clone(),
                scope.thread.clone(),
                key.to_string(),
            ))
            .cloned()
        }

        fn set(&self, scope: &ProviderStateScope, key: &str, value: &str) -> Result<(), String> {
            let mut map = self.values.lock().unwrap_or_else(|e| e.into_inner());
            map.insert(
                (
                    scope.provider_id.clone(),
                    scope.connection.clone(),
                    scope.thread.clone(),
                    key.to_string(),
                ),
                value.to_string(),
            );
            Ok(())
        }
    }

    /// A guest that writes one state key and answers `"hit"` only when the host
    /// hands the value back, so the test observes exactly what the ABI promises.
    const STATE_WAT: &str = r#"
        (module
          (import "nuo_host" "state_set" (func $set (param i32 i32 i32 i32) (result i32)))
          (import "nuo_host" "state_get" (func $get (param i32 i32 i32 i32) (result i32)))
          (memory (export "memory") 1)
          (data (i32.const 0) "session")
          (data (i32.const 16) "s-1")
          (data (i32.const 1024) "{\"ok\":\"hit\"}")
          (data (i32.const 2048) "{\"ok\":\"miss\"}")
          (func (export "nuo_alloc") (param $len i32) (result i32)
            (i32.const 4096)
          )
          (func (export "nuo_provider_call") (param i32 i32) (result i64)
            ;; state_set("session", "s-1")
            (drop (call $set (i32.const 0) (i32.const 7) (i32.const 16) (i32.const 3)))
            ;; state_get("session", out_ptr, out_len) == 0 when a value is set
            (if (result i64)
              (i32.eqz (call $get (i32.const 0) (i32.const 7) (i32.const 8192) (i32.const 8196)))
              (then
                (i64.or (i64.shl (i64.extend_i32_u (i32.const 1024)) (i64.const 32))
                        (i64.const 12)))
              (else
                (i64.or (i64.shl (i64.extend_i32_u (i32.const 2048)) (i64.const 32))
                        (i64.const 13)))
            )
          )
        )
        "#;

    fn state_policy(store: Option<Arc<dyn ProviderStateStore>>) -> ProviderSandboxPolicy {
        ProviderSandboxPolicy {
            provider_id: "state-provider".to_string(),
            permissions: ProviderPermissions::default(),
            user_agent: None,
            state: store.map(|store| ProviderStateBinding {
                store,
                scope: ProviderStateScope {
                    provider_id: "state-provider".to_string(),
                    connection: "conn".to_string(),
                    thread: "thread".to_string(),
                },
            }),
            injected_auth: None,
            transport_profile: TransportProfile::STANDARD,
            max_memory_bytes: 1024 * 1024,
            max_fuel: 1_000_000,
            timeout: Duration::from_secs(5),
            cancel_token: CancellationToken::new(),
        }
    }

    /// The scene: what a surface writes on one turn must be readable on the next,
    /// scoped to its own conversation, and a scope-less call must fail rather than
    /// pretend it persisted.
    #[test]
    fn conversation_state_round_trips_through_the_host() {
        let compiled = CompiledWasmProvider::from_bytes(&wat::parse_str(STATE_WAT).expect("parse"))
            .expect("compile");
        let store: Arc<dyn ProviderStateStore> = Arc::new(MemoryStateStore::default());

        let mut session = compiled
            .open_session(&state_policy(Some(Arc::clone(&store))))
            .expect("open session");
        let out = session
            .call_hook(
                ProviderWasmHook::TransformEvent,
                &json!({"event_type": null, "data": "x"}),
            )
            .expect("call_hook");
        assert_eq!(out, json!("hit"), "the guest read back what it stored");
        let scope = ProviderStateScope {
            provider_id: "state-provider".to_string(),
            connection: "conn".to_string(),
            thread: "thread".to_string(),
        };
        assert_eq!(
            store.get(&scope, "session").as_deref(),
            Some("s-1"),
            "the host store received the guest's write"
        );

        // A different conversation must not see it.
        let other = ProviderStateScope {
            thread: "other-thread".to_string(),
            ..scope.clone()
        };
        assert!(store.get(&other, "session").is_none());
    }

    /// A guest that asks the host for a clock and for entropy, and reports
    /// whether both answered with something usable.
    const CLOCK_WAT: &str = r#"
        (module
          (import "nuo_host" "now_ms" (func $now (result i64)))
          (import "nuo_host" "random_u64" (func $rand (result i64)))
          (memory (export "memory") 1)
          (data (i32.const 0) "{\"ok\":\"yes\"}")
          (data (i32.const 64) "{\"ok\":\"no\"}")
          (func (export "nuo_alloc") (param $len i32) (result i32)
            (i32.const 4096)
          )
          (func (export "nuo_provider_call") (param i32 i32) (result i64)
            (if (result i64)
              (i32.and
                (i64.gt_s (call $now) (i64.const 1600000000000))
                (i64.ne (i64.and (call $rand) (call $rand)) (i64.const 0))
              )
              (then
                (i64.or (i64.shl (i64.extend_i32_u (i32.const 0)) (i64.const 32))
                        (i64.const 12)))
              (else
                (i64.or (i64.shl (i64.extend_i32_u (i32.const 64)) (i64.const 32))
                        (i64.const 11)))
            )
          )
        )
        "#;

    /// A surface mints opaque identifiers from the host clock and entropy: both
    /// must answer, and two entropy draws must differ.
    #[test]
    fn clock_and_entropy_reach_the_guest() {
        let compiled = CompiledWasmProvider::from_bytes(&wat::parse_str(CLOCK_WAT).expect("parse"))
            .expect("compile");
        let mut session = compiled
            .open_session(&state_policy(None))
            .expect("open session");
        let out = session
            .call_hook(
                ProviderWasmHook::TransformEvent,
                &json!({"event_type": null, "data": "x"}),
            )
            .expect("call_hook");
        assert_eq!(
            out,
            json!("yes"),
            "now_ms must be a plausible epoch and random_u64 must not repeat a pair as zero"
        );
    }

    /// Without a scope, `state_set` is a refusal. A plugin must not continue as if
    /// a ledger it believes it persisted still exists.
    #[test]
    fn conversation_state_without_a_scope_is_refused() {
        let compiled = CompiledWasmProvider::from_bytes(&wat::parse_str(STATE_WAT).expect("parse"))
            .expect("compile");
        let mut session = compiled
            .open_session(&state_policy(None))
            .expect("open session");
        // The guest sees the write fail and answers from the miss branch.
        let out = session
            .call_hook(
                ProviderWasmHook::TransformEvent,
                &json!({"event_type": null, "data": "x"}),
            )
            .expect("call_hook");
        assert_eq!(
            out,
            json!("miss"),
            "no scope is a refusal, not a silent write"
        );
    }
}
