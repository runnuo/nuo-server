//! Minimal guest SDK for Nuo Core WASM Provider Plugins (`nuo_provider_abi_v1`).
//!
//! Exports `nuo_alloc` and `nuo_dealloc` and provides safe wrappers around the
//! `"nuo_host"` imports (`log`, `env_get`, `http_request`).

use std::collections::BTreeMap;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[link(wasm_import_module = "nuo_host")]
unsafe extern "C" {
    fn log(level: i32, ptr: i32, len: i32);
    fn env_get(key_ptr: i32, key_len: i32, out_ptr_ptr: i32, out_len_ptr: i32) -> i32;
    fn http_request(req_ptr: i32, req_len: i32, out_ptr_ptr: i32, out_len_ptr: i32) -> i32;
    fn state_get(key_ptr: i32, key_len: i32, out_ptr_ptr: i32, out_len_ptr: i32) -> i32;
    fn state_set(key_ptr: i32, key_len: i32, val_ptr: i32, val_len: i32) -> i32;
    fn now_ms() -> i64;
    fn random_u64() -> i64;
}

const HEX: &[u8; 16] = b"0123456789abcdef";

/// Wall-clock milliseconds since the Unix epoch.
///
/// Provider plugins are the only guests that receive this: a surface mints
/// opaque identifiers its upstream only checks for shape and stability, and
/// inventing them from whatever state the guest holds would make them collide
/// across processes sharing one upstream.
pub fn host_now_ms() -> i64 {
    unsafe { now_ms() }
}

/// 64 random bits from the host.
pub fn host_random_u64() -> u64 {
    unsafe { random_u64() as u64 }
}

/// A random, version-4-shaped UUID string.
pub fn host_uuid_v4() -> String {
    let hi = host_random_u64();
    let lo = host_random_u64();
    let mut bytes = [0u8; 16];
    bytes[..8].copy_from_slice(&hi.to_le_bytes());
    bytes[8..].copy_from_slice(&lo.to_le_bytes());
    // RFC 4122 4.4: version 4 in the high nibble of byte 6, variant 10 in the
    // top bits of byte 8.
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let mut out = String::with_capacity(36);
    for (index, byte) in bytes.iter().enumerate() {
        if matches!(index, 4 | 6 | 8 | 10) {
            out.push('-');
        }
        out.push(char::from(HEX[(byte >> 4) as usize]));
        out.push(char::from(HEX[(byte & 0x0f) as usize]));
    }
    out
}

#[unsafe(no_mangle)]
pub extern "C" fn nuo_alloc(len: i32) -> i32 {
    if len <= 0 {
        return 0;
    }
    let mut buf = Vec::<u8>::with_capacity(len as usize);
    let ptr = buf.as_mut_ptr();
    std::mem::forget(buf);
    ptr as i32
}

#[unsafe(no_mangle)]
pub extern "C" fn nuo_dealloc(ptr: i32, len: i32) {
    if ptr == 0 || len <= 0 {
        return;
    }
    unsafe {
        let _ = Vec::from_raw_parts(ptr as *mut u8, 0, len as usize);
    }
}

pub fn host_log(level: i32, msg: &str) {
    unsafe {
        log(level, msg.as_ptr() as i32, msg.len() as i32);
    }
}

pub fn host_env_get(key: &str) -> Option<String> {
    let mut out_ptr: i32 = 0;
    let mut out_len: i32 = 0;
    let code = unsafe {
        env_get(
            key.as_ptr() as i32,
            key.len() as i32,
            &mut out_ptr as *mut i32 as i32,
            &mut out_len as *mut i32 as i32,
        )
    };
    if code != 0 || out_ptr == 0 || out_len < 0 {
        return None;
    }
    let bytes = unsafe { std::slice::from_raw_parts(out_ptr as *const u8, out_len as usize) };
    String::from_utf8(bytes.to_vec()).ok()
}

/// Read one host-owned conversation-state key.
///
/// The host scopes it to (this plugin, this connection, this conversation), so
/// a key is only ever the plugin's own name for a fact. `None` means "never
/// written" — distinct from a value stored as an empty string.
pub fn host_state_get(key: &str) -> Option<String> {
    let mut out_ptr: i32 = 0;
    let mut out_len: i32 = 0;
    let code = unsafe {
        state_get(
            key.as_ptr() as i32,
            key.len() as i32,
            &mut out_ptr as *mut i32 as i32,
            &mut out_len as *mut i32 as i32,
        )
    };
    if code != 0 || out_ptr == 0 || out_len < 0 {
        return None;
    }
    let bytes = unsafe { std::slice::from_raw_parts(out_ptr as *const u8, out_len as usize) };
    String::from_utf8(bytes.to_vec()).ok()
}

/// Write one host-owned conversation-state key, durably.
///
/// Returns an error when the host has no scope for this call (a control-plane
/// hook outside a conversation) or the write failed. A plugin must treat that as
/// "the ledger does not exist" rather than continuing as if it did.
pub fn host_state_set(key: &str, value: &str) -> Result<(), String> {
    let code = unsafe {
        state_set(
            key.as_ptr() as i32,
            key.len() as i32,
            value.as_ptr() as i32,
            value.len() as i32,
        )
    };
    if code == 0 {
        Ok(())
    } else {
        Err(format!("state_set failed with code {code}"))
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct HttpRequest {
    pub method: String,
    pub url: String,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    /// Ask the host to inject the connection's active credential header.
    pub use_connection_auth: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct HttpResponse {
    pub status: u16,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    pub body: String,
}

pub fn host_http_request(req: &HttpRequest) -> Result<HttpResponse, String> {
    let raw = serde_json::to_vec(req).map_err(|e| e.to_string())?;
    let mut out_ptr: i32 = 0;
    let mut out_len: i32 = 0;
    let code = unsafe {
        http_request(
            raw.as_ptr() as i32,
            raw.len() as i32,
            &mut out_ptr as *mut i32 as i32,
            &mut out_len as *mut i32 as i32,
        )
    };
    if code != 0 {
        return Err(format!("host http_request failed with code {code}"));
    }
    let bytes = unsafe { std::slice::from_raw_parts(out_ptr as *const u8, out_len as usize) };
    serde_json::from_slice(bytes).map_err(|e| e.to_string())
}

/// The canonical error kinds a `map_error` hook may claim.
///
/// Mirrors `nuo_protocol::ProviderErrorKind` by value; the host decodes the same
/// names, so a guest never has to depend on the host crate to classify.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub enum ErrorKind {
    Transport,
    Unreachable,
    Timeout,
    RateLimited,
    QuotaExhausted,
    Authentication,
    InvalidRequest,
    ContextOverflow,
    PayloadTooLarge,
    Upstream,
    Decode,
    Protocol,
    Unavailable,
    Other,
}

/// What a `map_error` hook returns to claim an upstream failure.
///
/// Return `None` from the hook instead to defer to the host's own
/// classification — the right answer when the surface has nothing to add.
#[derive(Debug, Clone, Serialize)]
pub struct ClassifiedError {
    pub kind: ErrorKind,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry_after_ms: Option<u64>,
}

/// Read `parse_response`'s input: the decoded upstream body, verbatim.
///
/// The hook returns a canonical completion object
/// (`{"message": {...}, "meta": {...}}`). The host decodes and validates it, so a
/// malformed completion is a protocol error rather than a silently-empty answer.
pub fn parse_response_body(input: &Value) -> Option<&Value> {
    input.get("body")
}

/// Read `map_error`'s input: `(status, body)`.
pub fn map_error_input(input: &Value) -> (u16, &str) {
    let status = input
        .get("status")
        .and_then(Value::as_u64)
        .and_then(|s| u16::try_from(s).ok())
        .unwrap_or(0);
    let body = input.get("body").and_then(Value::as_str).unwrap_or("");
    (status, body)
}

#[derive(Deserialize)]
pub struct HookCall {
    pub hook: String,
    pub input: Value,
}

/// Dispatch helper for `nuo_provider_call(ptr, len) -> i64`.
pub fn dispatch<F>(ptr: i32, len: i32, handler: F) -> i64
where
    F: FnOnce(&str, Value) -> Result<Value, String>,
{
    let input = unsafe { std::slice::from_raw_parts(ptr as *const u8, len.max(0) as usize) };
    let envelope = match serde_json::from_slice::<HookCall>(input) {
        Ok(call) => match handler(&call.hook, call.input) {
            Ok(ok) => json!({ "ok": ok }),
            Err(err) => json!({ "err": err }),
        },
        Err(err) => json!({ "err": format!("invalid hook call envelope: {err}") }),
    };
    let mut out = serde_json::to_vec(&envelope).unwrap_or_else(|_| b"{\"err\":\"encode\"}".to_vec());
    let out_len = out.len() as i32;
    let out_ptr = out.as_mut_ptr() as i32;
    std::mem::forget(out);
    ((out_ptr as u64) << 32 | (out_len as u32 as u64)) as i64
}
