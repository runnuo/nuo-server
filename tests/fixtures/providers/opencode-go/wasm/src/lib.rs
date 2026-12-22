//! Offline responses for the server's plugin sandbox tests.
use nuo_provider_plugin_sdk::dispatch;
use serde_json::json;

#[unsafe(no_mangle)]
pub extern "C" fn nuo_provider_call(ptr: i32, len: i32) -> i64 {
    dispatch(ptr, len, |hook, _| match hook {
        "fetch_catalog" => Ok(json!({"models": [{
            "id": "fixture-chat", "context_window": 1000000,
            "tool_call": true, "vision": true, "effort_levels": ["low", "high"]
        }]})),
        "fetch_usage" => Ok(json!({"quota": {"kind": "periodic", "buckets": [{
            "label": "Weekly", "window": "weekly", "used_fraction": 0.25
        }]}})),
        other => Err(format!("unsupported hook: {other}")),
    })
}
