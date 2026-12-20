//! Kimi Code: plan balance.
//!
//! `GET /v1/users/me/balance` reports the plan's available balance. The endpoint
//! lives on the Moonshot host rather than the coding wire prefix, so the package
//! derives it from the configured base.

use std::collections::BTreeMap;

use nuo_provider_plugin_sdk::{HttpRequest, dispatch, host_http_request};
use serde_json::{Value, json};

#[unsafe(no_mangle)]
pub extern "C" fn nuo_provider_call(ptr: i32, len: i32) -> i64 {
    dispatch(ptr, len, |hook, input| match hook {
        "fetch_usage" => {
            let resp = host_http_request(&HttpRequest {
                method: "GET".into(),
                url: balance_url(&input),
                headers: BTreeMap::new(),
                body: None,
                use_connection_auth: true,
            })?;
            if resp.status >= 400 {
                return Err(format!("kimi balance HTTP {}: {}", resp.status, resp.body));
            }
            let raw: Value = serde_json::from_str(&resp.body).map_err(|e| e.to_string())?;
            Ok(parse_balance(&raw))
        }
        other => Err(format!("unsupported hook: {other}")),
    })
}

/// `/v1/users/me/balance` on the Moonshot host.
///
/// A coding-plan base (`api.kimi.com/coding/v1`) and the platform base
/// (`api.moonshot.cn/v1`) both address the same account balance endpoint on the
/// Moonshot host.
fn balance_url(input: &Value) -> String {
    let base = input
        .get("base_url")
        .and_then(Value::as_str)
        .unwrap_or("https://api.moonshot.cn/v1");
    let trimmed = base.trim_end_matches('/');
    let root = trimmed.strip_suffix("/v1").unwrap_or(trimmed);
    if root.contains("moonshot") {
        format!("{root}/v1/users/me/balance")
    } else {
        "https://api.moonshot.cn/v1/users/me/balance".to_string()
    }
}

fn parse_balance(raw: &Value) -> Value {
    let data = raw.get("data").unwrap_or(raw);
    let available = data
        .get("available_balance")
        .and_then(Value::as_f64)
        .or_else(|| data.get("balance").and_then(Value::as_f64));

    let windows = match available {
        Some(amount) => vec![json!({
            "label": "Plan balance",
            "remaining": amount,
            "unit": "CNY",
        })],
        None => Vec::new(),
    };

    json!({
        "kind": "periodic",
        "available": !data
            .get("available_balance")
            .and_then(Value::as_f64)
            .is_some_and(|amount| amount <= 0.0),
        "windows": windows,
    })
}
