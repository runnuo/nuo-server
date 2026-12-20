//! Google Antigravity (Cloud Code Assist) Provider Plugin.
//!
//! The shipped `agy` CLI talks to `cloudcode-pa.googleapis.com` through a
//! `v1internal` envelope: the protocol body is wrapped in
//! `{project, requestId, requestType, model, sessionId, request}`, the stream
//! delivers frames whose payload nests one `response` member deeper, and the
//! backend keeps per-conversation bookkeeping the client must echo
//! (`sessionId`, `request.labels`).
//!
//! Every one of those facts lives here. The host supplies three things it alone
//! knows — the wire model, the companion project, and conversation-scoped state —
//! and executes the phases below; it never learns what `sessionId` means.

use std::collections::BTreeMap;

use nuo_provider_plugin_sdk::{
    ClassifiedError, ErrorKind, HttpRequest, dispatch, host_http_request, host_now_ms,
    host_random_u64, host_state_get, host_state_set, host_uuid_v4, map_error_input,
    parse_response_body,
};
use serde_json::{Value, json};

/// The conversation bookkeeping key. Opaque to the host.
const SESSION_KEY: &str = "cloudcode.session_id";
/// Per-round cascade identities, minted once and reused by the round's steps.
const CASCADE_KEY: &str = "cloudcode.cascade";
/// Monotonic step counter within the current cascade.
const STEP_KEY: &str = "cloudcode.step";

pub const REQUEST_TYPE_AGENT: &str = "agent";
pub const REQUEST_TYPE_CHECKPOINT: &str = "checkpoint";

#[unsafe(no_mangle)]
pub extern "C" fn nuo_provider_call(ptr: i32, len: i32) -> i64 {
    dispatch(ptr, len, |hook, input| match hook {
        "fetch_catalog" => {
            let base = input
                .get("base_url")
                .and_then(Value::as_str)
                .unwrap_or("https://daily-cloudcode-pa.googleapis.com");
            let url = format!("{}/v1internal:fetchAvailableModels", base.trim_end_matches('/'));
            let mut headers = BTreeMap::new();
            headers.insert("Content-Type".into(), "application/json".into());
            let resp = host_http_request(&HttpRequest {
                method: "POST".into(),
                url,
                headers,
                body: Some("{}".into()),
                use_connection_auth: true,
            })?;
            if resp.status >= 400 {
                return Err(format!("antigravity catalog HTTP {}: {}", resp.status, resp.body));
            }
            let raw: Value = serde_json::from_str(&resp.body).map_err(|e| e.to_string())?;
            let models: Vec<Value> = raw
                .get("models")
                .and_then(Value::as_object)
                .map(|map| {
                    map.iter()
                        .map(|(id, meta)| {
                            json!({
                                "id": id,
                                "name": meta.get("displayName").and_then(Value::as_str),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            Ok(json!({ "models": models }))
        }
        // Wrap the protocol body in the Cloud Code envelope. Everything the
        // backend checks in isolation lives here: the model it addresses, a
        // fresh request id, the request type, and the conversation's session id.
        "reshape_body" => {
            let body = input.get("body").cloned().unwrap_or_else(|| json!({}));
            let model = input
                .get("model")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let project = input
                .get("project")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|project| !project.is_empty())
                .unwrap_or("aicode-consumers");

            let session_id = conversation_session_id()?;
            let (request_id, step) = next_agent_request()?;
            let cascade = cascade_ids();

            let mut inner = body;
            if let Some(object) = inner.as_object_mut() {
                object.insert("sessionId".into(), json!(session_id));
                object.insert(
                    "labels".into(),
                    json!({
                        "cascade_id": cascade.0,
                        "root_cascade_id": cascade.0,
                        "trajectory_id": cascade.1,
                        "request_id": format!("{}-{}", cascade.1, step),
                        "last_step_index": step.to_string(),
                        "model_enum": "MODEL_UNSPECIFIED",
                        "used_claude": if model.starts_with("claude-") { "true" } else { "false" },
                        "used_claude_conservative": "false",
                        "used_non_gemini_model": if model.starts_with("gemini") { "false" } else { "true" },
                    }),
                );
            }

            Ok(json!({
                "body": {
                    "project": project,
                    "requestId": request_id,
                    "requestType": REQUEST_TYPE_AGENT,
                    "model": model,
                    "sessionId": session_id,
                    "request": inner,
                },
                "identity_headers": [],
            }))
        }

        // The stream nests each chunk's payload one `response` member deeper.
        "transform_event" => {
            let data = input.get("data").and_then(Value::as_str).unwrap_or("");
            if data.trim() == "[DONE]" {
                return Ok(json!({ "kind": "terminal" }));
            }
            let Ok(parsed) = serde_json::from_str::<Value>(data) else {
                return Ok(json!({ "kind": "delta", "data": data }));
            };
            match parsed.get("response") {
                Some(inner) => Ok(json!({ "kind": "delta", "data": inner.to_string() })),
                None => Ok(json!({ "kind": "delta", "data": data })),
            }
        }

        // The non-streaming body is enveloped the same way.
        "parse_response" => {
            let body = parse_response_body(&input)
                .cloned()
                .ok_or_else(|| "parse_response input has no body".to_string())?;
            let inner = body.get("response").cloned().unwrap_or(body);
            parse_google_completion(&inner)
        }

        // Cloud Code reports a spent plan inside the envelope, where the generic
        // classifier sees only an HTTP status.
        "map_error" => {
            let (status, body) = map_error_input(&input);
            if let Some(error) = classify(body) {
                return Ok(serde_json::to_value(ClassifiedError {
                    kind: error.0,
                    message: error.1,
                    retry_after_ms: None,
                })
                .map_err(|e| e.to_string())?);
            }
            let _ = status;
            Ok(Value::Null)
        }

        other => Err(format!("unsupported hook: {other}")),
    })
}

/// The conversation's `sessionId`: a negative int64 minted once and then stable
/// across every turn and every resume of the same conversation.
fn conversation_session_id() -> Result<String, String> {
    if let Some(existing) = host_state_get(SESSION_KEY) {
        return Ok(existing);
    }
    // A negative int64 as a decimal string: the shape the shipped client sends
    // (magnitude < 2^63, never zero). The backend only checks that it is opaque
    // and stable, so real entropy is the right source.
    let magnitude = (host_random_u64() % (i64::MAX as u64 - 1)) + 1;
    let value = format!("-{magnitude}");
    host_state_set(SESSION_KEY, &value)?;
    Ok(value)
}

/// Mint the round's cascade identity once, then reuse it for the round's steps.
fn cascade_ids() -> (String, String) {
    let stored = host_state_get(CASCADE_KEY).and_then(|raw| {
        let parsed: Value = serde_json::from_str(&raw).ok()?;
        Some((
            parsed.get("cascade")?.as_str()?.to_string(),
            parsed.get("trajectory")?.as_str()?.to_string(),
        ))
    });
    if let Some(ids) = stored {
        return ids;
    }
    let cascade = host_uuid_v4();
    let trajectory = host_uuid_v4();
    let _ = host_state_set(
        CASCADE_KEY,
        &json!({ "cascade": cascade, "trajectory": trajectory }).to_string(),
    );
    (cascade, trajectory)
}

/// `agent/{uuid4}/{epoch-ms}/{uuid4}/{counter}` plus the 0-based step index.
fn next_agent_request() -> Result<(String, u64), String> {
    let step = host_state_get(STEP_KEY)
        .and_then(|raw| raw.parse::<u64>().ok())
        .unwrap_or(0);
    host_state_set(STEP_KEY, &(step + 1).to_string())?;
    let request_id = format!(
        "agent/{}/{}/{}/{}",
        host_uuid_v4(),
        host_now_ms(),
        host_uuid_v4(),
        step + 1
    );
    Ok((request_id, step))
}

/// Turn an unwrapped Google `generateContent` body into the canonical completion.
///
/// The host decodes and validates the result, so this only has to name the
/// fields; a malformed completion surfaces as a protocol error rather than an
/// empty answer.
fn parse_google_completion(body: &Value) -> Result<Value, String> {
    let candidate = body
        .get("candidates")
        .and_then(Value::as_array)
        .and_then(|candidates| candidates.first())
        .ok_or_else(|| "response carries no candidates".to_string())?;

    let mut text = String::new();
    let mut calls = Vec::new();
    if let Some(parts) = candidate
        .get("content")
        .and_then(|content| content.get("parts"))
        .and_then(Value::as_array)
    {
        for part in parts {
            if let Some(chunk) = part.get("text").and_then(Value::as_str) {
                text.push_str(chunk);
            }
            if let Some(call) = part.get("functionCall") {
                calls.push(json!({
                    "id": call.get("id").and_then(Value::as_str).unwrap_or_default(),
                    "name": call.get("name").and_then(Value::as_str).unwrap_or_default(),
                    "arguments": call
                        .get("args")
                        .map(ToString::to_string)
                        .unwrap_or_else(|| "{}".to_string()),
                }));
            }
        }
    }

    let usage = body.get("usageMetadata").map(|usage| {
        json!({
            "input_tokens": usage.get("promptTokenCount").and_then(Value::as_u64).unwrap_or(0),
            "output_tokens": usage.get("candidatesTokenCount").and_then(Value::as_u64).unwrap_or(0),
        })
    });

    Ok(json!({
        "message": {
            "role": "assistant",
            "content": text,
            "tool_calls": calls,
        },
        "meta": { "usage": usage },
    }))
}

/// Recognize the refusals the generic HTTP classifier cannot see.
fn classify(body: &str) -> Option<(ErrorKind, String)> {
    let lowered = body.to_ascii_lowercase();
    if lowered.contains("resource_exhausted") || lowered.contains("quota") {
        return Some((
            ErrorKind::QuotaExhausted,
            "the Cloud Code plan refused this turn (quota exhausted)".to_string(),
        ));
    }
    if lowered.contains("api key not valid") || lowered.contains("unauthenticated") {
        return Some((
            ErrorKind::Authentication,
            "the Cloud Code credential was refused".to_string(),
        ));
    }
    None
}
