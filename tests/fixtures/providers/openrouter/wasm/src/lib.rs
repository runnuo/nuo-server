//! OpenRouter: key quota.
//!
//! `GET /auth/key` reports the key's spend against its limit plus the
//! free-tier/paid rate window the account is currently on.

use std::collections::BTreeMap;

use nuo_provider_plugin_sdk::{HttpRequest, dispatch, host_http_request};
use serde_json::{Value, json};

#[unsafe(no_mangle)]
pub extern "C" fn nuo_provider_call(ptr: i32, len: i32) -> i64 {
    dispatch(ptr, len, |hook, input| match hook {
        "fetch_usage" => {
            let base = input
                .get("base_url")
                .and_then(Value::as_str)
                .unwrap_or("https://openrouter.ai/api/v1");
            // `/auth/key` sits under the versioned root, unlike the balance
            // endpoints of the other surfaces.
            let resp = host_http_request(&HttpRequest {
                method: "GET".into(),
                url: format!("{}/auth/key", base.trim_end_matches('/')),
                headers: BTreeMap::new(),
                body: None,
                use_connection_auth: true,
            })?;
            if resp.status >= 400 {
                return Err(format!("openrouter auth/key HTTP {}: {}", resp.status, resp.body));
            }
            let raw: Value = serde_json::from_str(&resp.body).map_err(|e| e.to_string())?;
            Ok(parse_key(&raw))
        }
        other => Err(format!("unsupported hook: {other}")),
    })
}

/// The key's spend against its limit, as a periodic window.
fn parse_key(raw: &Value) -> Value {
    let data = raw.get("data").unwrap_or(raw);
    let usage = data.get("usage").and_then(Value::as_f64).unwrap_or(0.0);
    let limit = data.get("limit").and_then(Value::as_f64);

    let mut windows = Vec::new();
    if let Some(limit) = limit {
        windows.push(json!({
            "label": "Key spend",
            "used": usage,
            "limit": limit,
            "remaining": (limit - usage).max(0.0),
            "unit": "USD",
        }));
    } else {
        // An unlimited key still reports what it spent; saying "no limit" is
        // more honest than omitting the row.
        windows.push(json!({
            "label": "Key spend",
            "used": usage,
            "unit": "USD",
        }));
    }

    json!({
        "kind": "periodic",
        "available": data.get("is_free_tier").and_then(Value::as_bool) != Some(false),
        "windows": windows,
    })
}
