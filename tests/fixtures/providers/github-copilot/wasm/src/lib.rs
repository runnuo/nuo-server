use std::collections::BTreeMap;
use nuo_provider_plugin_sdk::{HttpRequest, dispatch, host_http_request};
use serde_json::{Value, json};

#[unsafe(no_mangle)]
pub extern "C" fn nuo_provider_call(ptr: i32, len: i32) -> i64 {
    dispatch(ptr, len, |hook, input| match hook {
        "fetch_catalog" => {
            let base = input.get("base_url").and_then(Value::as_str).unwrap_or("https://api.githubcopilot.com");
            let url = format!("{}/models", base.trim_end_matches('/'));
            let mut headers = BTreeMap::new();
            headers.insert("Copilot-Integration-Id".into(), "vscode-chat".into());
            headers.insert("Editor-Version".into(), "vscode/1.99.0".into());
            let resp = host_http_request(&HttpRequest {
                method: "GET".into(),
                url,
                headers,
                body: None,
                use_connection_auth: true,
            })?;
            if resp.status >= 400 {
                return Err(format!("copilot catalog HTTP {}: {}", resp.status, resp.body));
            }
            let raw: Value = serde_json::from_str(&resp.body).map_err(|e| e.to_string())?;
            let models: Vec<Value> = raw.get("data").and_then(Value::as_array).cloned().unwrap_or_default()
                .into_iter()
                .filter_map(|m| {
                    let id = m.get("id")?.as_str()?.to_string();
                    let name = m.get("name").and_then(Value::as_str).map(str::to_string);
                    Some(json!({ "id": id, "name": name }))
                })
                .collect();
            Ok(json!({ "models": models }))
        }
        other => Err(format!("unsupported hook: {other}")),
    })
}
