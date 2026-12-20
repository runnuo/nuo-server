use std::collections::BTreeMap;
use nuo_provider_plugin_sdk::{HttpRequest, dispatch, host_http_request};
use serde_json::{Value, json};

#[unsafe(no_mangle)]
pub extern "C" fn nuo_provider_call(ptr: i32, len: i32) -> i64 {
    dispatch(ptr, len, |hook, input| match hook {
        "fetch_catalog" => {
            let base = input.get("base_url").and_then(Value::as_str).unwrap_or("https://api3.qoder.sh");
            let url = format!("{}/algo/api/v2/model/list", base.trim_end_matches('/'));
            let resp = host_http_request(&HttpRequest {
                method: "GET".into(),
                url,
                headers: BTreeMap::new(),
                body: None,
                use_connection_auth: true,
            })?;
            if resp.status >= 400 {
                return Err(format!("qoder catalog HTTP {}: {}", resp.status, resp.body));
            }
            let raw: Value = serde_json::from_str(&resp.body).map_err(|e| e.to_string())?;
            Ok(json!({ "models": raw.get("models").cloned().unwrap_or_else(|| json!([])) }))
        }
        "reshape_body" => Ok(json!({ "body": input, "identity_headers": [] })),
        "encode_body" => {
            let b64 = input.get("body_base64").and_then(Value::as_str).unwrap_or("");
            Ok(json!({ "body_base64": b64 }))
        }
        "sign_request" => Ok(json!({ "headers": [] })),
        "transform_event" => {
            let event_type = input.get("event_type").and_then(Value::as_str);
            let data = input.get("data").and_then(Value::as_str).unwrap_or("");
            if event_type == Some("finish") || data.trim() == "[DONE]" {
                return Ok(json!({ "kind": "terminal" }));
            }
            if let Ok(v) = serde_json::from_str::<Value>(data)
                && let Some(body) = v.get("body").and_then(Value::as_str)
            {
                return Ok(json!({ "kind": "delta", "data": body }));
            }
            Ok(json!({ "kind": "delta", "data": data }))
        }
        other => Err(format!("unsupported hook: {other}")),
    })
}
