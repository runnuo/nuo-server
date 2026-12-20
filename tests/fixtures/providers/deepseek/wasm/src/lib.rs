//! DeepSeek: catalog discovery and balance quota.
//!
//! `/models` publishes an `effort` object per entry — accepted levels, and which
//! one the platform treats as default. No other surface publishes that shape, so
//! discovery is this package's own hook instead of a shared parser.
//!
//! `/user/balance` reports the account's cash + granted balance.

use std::collections::BTreeMap;

use nuo_provider_plugin_sdk::{HttpRequest, dispatch, host_http_request};
use serde_json::{Value, json};

#[unsafe(no_mangle)]
pub extern "C" fn nuo_provider_call(ptr: i32, len: i32) -> i64 {
    dispatch(ptr, len, |hook, input| match hook {
        "fetch_catalog" => {
            let base = base_url(&input, "https://api.deepseek.com/v1");
            let resp = host_http_request(&HttpRequest {
                method: "GET".into(),
                url: format!("{}/models", base.trim_end_matches('/')),
                headers: BTreeMap::new(),
                body: None,
                use_connection_auth: true,
            })?;
            if resp.status >= 400 {
                return Err(format!("deepseek catalog HTTP {}: {}", resp.status, resp.body));
            }
            let raw: Value = serde_json::from_str(&resp.body).map_err(|e| e.to_string())?;
            let models = raw
                .get("data")
                .and_then(Value::as_array)
                .map(|entries| entries.iter().filter_map(parse_model).collect::<Vec<_>>())
                .unwrap_or_default();
            Ok(json!({ "models": models }))
        }
        "fetch_usage" => {
            let base = base_url(&input, "https://api.deepseek.com");
            // The balance endpoint sits at the host root, not under the versioned
            // wire prefix the chat calls use.
            let trimmed = base.trim_end_matches('/');
            let root = trimmed.strip_suffix("/v1").unwrap_or(trimmed);
            let resp = host_http_request(&HttpRequest {
                method: "GET".into(),
                url: format!("{root}/user/balance"),
                headers: BTreeMap::new(),
                body: None,
                use_connection_auth: true,
            })?;
            if resp.status >= 400 {
                return Err(format!("deepseek balance HTTP {}: {}", resp.status, resp.body));
            }
            let raw: Value = serde_json::from_str(&resp.body).map_err(|e| e.to_string())?;
            Ok(parse_balance(&raw))
        }
        other => Err(format!("unsupported hook: {other}")),
    })
}

fn base_url(input: &Value, fallback: &str) -> String {
    input
        .get("base_url")
        .and_then(Value::as_str)
        .unwrap_or(fallback)
        .to_string()
}

/// One `/models` entry.
///
/// The `effort` object is DeepSeek's own publication: `valid_efforts` is the
/// accepted ladder and `default_effort` the platform's preferred rung. Both are
/// evidence, so they ride through as observed rather than inferred.
fn parse_model(entry: &Value) -> Option<Value> {
    let id = entry.get("id").and_then(Value::as_str)?;
    let effort = entry.get("effort").filter(|value| value.is_object());
    let effort_levels: Vec<String> = effort
        .and_then(|value| value.get("valid_efforts"))
        .and_then(Value::as_array)
        .map(|levels| {
            levels
                .iter()
                .filter_map(|level| level.as_str().map(str::to_ascii_lowercase))
                .collect()
        })
        .unwrap_or_default();

    Some(json!({
        "id": id,
        "name": entry.get("id").and_then(Value::as_str),
        "context_window": entry
            .get("context_length")
            .and_then(Value::as_u64)
            .or_else(|| entry.get("context_window").and_then(Value::as_u64)),
        "thinking": effort.is_some(),
        "effort_levels": effort_levels,
        "default_effort": effort
            .and_then(|value| value.get("default_effort"))
            .and_then(Value::as_str)
            .map(str::to_ascii_lowercase),
    }))
}

/// `/user/balance`, as the periodic-window quota shape the host renders.
fn parse_balance(raw: &Value) -> Value {
    let available = raw
        .get("is_available")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let currency = raw
        .get("balance_infos")
        .and_then(Value::as_array)
        .and_then(|infos| infos.first())
        .and_then(|info| info.get("currency"))
        .and_then(Value::as_str)
        .unwrap_or("CNY");

    let mut windows = Vec::new();
    if let Some(infos) = raw.get("balance_infos").and_then(Value::as_array) {
        for info in infos {
            let Some(total) = info.get("total_balance").and_then(Value::as_str) else {
                continue;
            };
            windows.push(json!({
                "label": format!(
                    "{} balance",
                    info.get("currency").and_then(Value::as_str).unwrap_or(currency)
                ),
                "remaining": total,
                "unit": info.get("currency").and_then(Value::as_str).unwrap_or(currency),
            }));
        }
    }

    json!({
        "kind": "periodic",
        "available": available,
        "windows": windows,
    })
}
