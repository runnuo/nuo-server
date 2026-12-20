//! Adapt MCP resource endpoints to the model's read-only tool surface.
use super::*;

/// Which MCP resource endpoint one adapter exposes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ResourceOp {
    List,
    Read,
}

/// A model-facing adapter for `resources/list` / `resources/read`.
///
/// MCP resources are a first-class part of the protocol, not a tool-server
/// extension. Exposing them as two read-only tools keeps the model's discovery
/// surface uniform: `tool_search` can activate them, the permission chain sees
/// a normal `ReadOnly` hazard, and `read` remains the only place a filesystem
/// path is resolved.
pub(super) struct McpResourceTool {
    pub(super) public_name: String,
    pub(super) operation: ResourceOp,
    pub(super) server: Arc<McpServer>,
}

#[async_trait]
impl Tool for McpResourceTool {
    fn name(&self) -> &str {
        &self.public_name
    }

    fn description(&self) -> &str {
        match self.operation {
            ResourceOp::List => "List the MCP server's resources and resource templates.",
            ResourceOp::Read => "Read one MCP resource by URI.",
        }
    }

    fn parameters_schema(&self) -> Value {
        match self.operation {
            ResourceOp::List => json!({
                "type": "object",
                "properties": {
                    "cursor": {"type": "string", "description": "Opaque pagination cursor"}
                },
                "additionalProperties": false
            }),
            ResourceOp::Read => json!({
                "type": "object",
                "properties": {
                    "uri": {"type": "string", "description": "Resource URI returned by list_resources"}
                },
                "required": ["uri"],
                "additionalProperties": false
            }),
        }
    }

    fn risk_profile(&self) -> nuo_tool_sdk::RiskProfile {
        nuo_tool_sdk::RiskProfile::ReadOnly
    }

    /// A resource read touches remote state, not the local filesystem. The
    /// empty declaration is explicit: it is parallelizable, and it never claims
    /// a path the scheduler would have to serialize against.
    fn accesses(&self, _arguments: &Value) -> nuo_tool_sdk::ToolAccesses {
        nuo_tool_sdk::ToolAccesses::none()
    }

    fn exposure(&self) -> nuo_tool_sdk::ToolExposure {
        if self.server.defer_tools() {
            nuo_tool_sdk::ToolExposure::Deferred
        } else {
            nuo_tool_sdk::ToolExposure::Direct
        }
    }

    fn timeout(&self) -> Option<std::time::Duration> {
        Some(MCP_REQUEST_TIMEOUT)
    }

    async fn execute(
        &self,
        ctx: &nuo_tool_sdk::ToolContext,
        arguments: Value,
    ) -> Result<nuo_tool_sdk::ToolOutput, nuo_tool_sdk::ToolError> {
        let request_id = Arc::new(AtomicU64::new(0));
        let done = CancellationToken::new();
        let watcher_done = done.clone();
        let watcher_server = Arc::clone(&self.server);
        let watcher_id = Arc::clone(&request_id);
        let watcher_cancel = ctx.cancel_token.clone();
        let watcher = tokio::spawn(async move {
            tokio::select! {
                biased;
                _ = watcher_cancel.cancelled() => {
                    let id = watcher_id.load(Ordering::Relaxed);
                    if id != 0 {
                        watcher_server.cancel_request(id).await;
                    }
                }
                _ = watcher_done.cancelled() => {}
            }
        });
        let mut progress = |progress: nuo_tool_sdk::ToolProgress| ctx.emit_progress(progress);
        let result = match self.operation {
            ResourceOp::List => {
                let mut params = json!({});
                if let Some(cursor) = arguments
                    .get("cursor")
                    .and_then(Value::as_str)
                    .filter(|cursor| !cursor.is_empty())
                {
                    params["cursor"] = json!(cursor);
                }
                self.server
                    .request_endpoint(
                        "resources/list",
                        params,
                        &ctx.cancel_token,
                        &mut progress,
                        Some(&request_id),
                    )
                    .await
                    .map(|result| {
                        let content = serde_json::to_string_pretty(&result).unwrap_or_default();
                        nuo_tool_sdk::ToolOutput::Structured {
                            content: nuo_protocol::untrusted::frame_with_note(
                                nuo_protocol::untrusted::Origin::Mcp,
                                &format!("resources/list on MCP server `{}`", self.server.name()),
                                &content,
                            ),
                            value: result,
                            failed: false,
                        }
                    })
            }
            ResourceOp::Read => {
                let uri = arguments
                    .get("uri")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        nuo_tool_sdk::ToolError::invalid_args(
                            self.public_name.clone(),
                            "missing `uri`",
                        )
                    })?;
                self.server
                    .request_endpoint(
                        "resources/read",
                        json!({"uri": uri}),
                        &ctx.cancel_token,
                        &mut progress,
                        Some(&request_id),
                    )
                    .await
                    .map(|result| render_resource_result(&result))
            }
        };
        done.cancel();
        watcher.abort();
        result.map_err(|error| match error {
            McpError::Cancelled => nuo_tool_sdk::ToolError::cancelled(self.public_name.clone()),
            other => {
                nuo_tool_sdk::ToolError::execution(self.public_name.clone(), other.to_string())
            }
        })
    }
}

/// Project one `resources/read` response into a model-facing output.
///
/// Text resources are third-party bytes served by an external process, so they
/// are framed as an `<untrusted origin="mcp">` region. A web page gets
/// that framing today; an MCP resource reaches the model through the same door
/// and must not be the one door without it.
pub(super) fn render_resource_result(result: &Value) -> nuo_tool_sdk::ToolOutput {
    use nuo_tool_sdk::tool_output::MediaPart;

    let mut parts = Vec::new();
    if let Some(contents) = result.get("contents").and_then(Value::as_array) {
        for item in contents {
            let uri = item.get("uri").and_then(Value::as_str).unwrap_or_default();
            let mime = item.get("mimeType").and_then(Value::as_str);
            if let Some(text) = item.get("text").and_then(Value::as_str) {
                parts.push(MediaPart::text(nuo_protocol::untrusted::frame_with_note(
                    nuo_protocol::untrusted::Origin::Mcp,
                    &format!("source: {uri}"),
                    text,
                )));
            } else if let Some(blob) = item.get("blob").and_then(Value::as_str) {
                match mime {
                    Some(mime) if mime.starts_with("image/") => {
                        parts.push(mcp_image_part(mime, blob));
                    }
                    _ => parts.push(MediaPart::Resource {
                        uri: uri.to_string(),
                        mime: mime.map(str::to_string),
                        name: item.get("name").and_then(Value::as_str).map(str::to_string),
                        text: None,
                    }),
                }
            }
        }
    }
    if parts.is_empty() {
        return nuo_tool_sdk::ToolOutput::text(nuo_protocol::untrusted::frame(
            nuo_protocol::untrusted::Origin::Mcp,
            &result.to_string(),
        ));
    }
    nuo_tool_sdk::ToolOutput::media(parts)
}
