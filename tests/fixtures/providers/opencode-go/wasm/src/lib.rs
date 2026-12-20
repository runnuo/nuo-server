use std::collections::BTreeMap;
use nuo_provider_plugin_sdk::{HttpRequest, dispatch, host_http_request};
use serde_json::{Value, json};

#[unsafe(no_mangle)]
pub extern "C" fn nuo_provider_call(ptr: i32, len: i32) -> i64 {
    dispatch(ptr, len, |hook, input| match hook {
        "fetch_usage" => {
            let base = input.get("base_url").and_then(Value::as_str).unwrap_or("https://opencode.ai/zen/go/v1");
            let url = format!("{}/usage", base.trim_end_matches('/'));
            let resp = host_http_request(&HttpRequest {
                method: "GET".into(),
                url,
                headers: BTreeMap::new(),
                body: None,
                use_connection_auth: true,
            })?;
            if resp.status >= 400 {
                return Err(format!("opencode-go usage HTTP {}: {}", resp.status, resp.body));
            }
            let raw: Value = serde_json::from_str(&resp.body).map_err(|e| e.to_string())?;
            Ok(json!({ "kind": "periodic", "windows": raw.get("windows").cloned().unwrap_or_else(|| json!([])) }))
        }
        other => Err(format!("unsupported hook: {other}")),
    })
}
