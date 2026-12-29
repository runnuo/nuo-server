use std::collections::BTreeMap;
use nuo_provider_plugin_sdk::{HttpRequest, dispatch, host_http_request};
use serde_json::{Value, json};

#[unsafe(no_mangle)]
pub extern "C" fn nuo_provider_call(ptr: i32, len: i32) -> i64 {
    dispatch(ptr, len, |hook, input| match hook {
        "fetch_catalog" => {
            let base = input.get("base_url").and_then(Value::as_str).unwrap_or("https://chatgpt.com/backend-api/codex");
            let url = format!(concat!("{}/models?client_version=", env!("CARGO_PKG_VERSION")), base.trim_end_matches('/'));
            let resp = host_http_request(&HttpRequest {
                method: "GET".into(),
                url,
                headers: BTreeMap::new(),
                body: None,
                use_connection_auth: true,
            })?;
            if !(200..300).contains(&resp.status) {
                return Err(format!("chatgpt-plan catalog HTTP {}", resp.status));
            }
            let raw: Value = serde_json::from_str(&resp.body).map_err(|e| e.to_string())?;
            let models: Vec<Value> = raw.get("models").and_then(Value::as_array).ok_or("missing or invalid models collection")?
                .iter()
                .filter_map(|m| {
                    let id = m.get("slug").or_else(|| m.get("id"))?.as_str()?.to_string();
                    let name = m.get("display_name").and_then(Value::as_str).map(str::to_string);
                    Some(json!({ "id": id, "name": name }))
                })
                .collect();
            Ok(json!({ "models": models }))
        }
        other => Err(format!("unsupported hook: {other}")),
    })
}
