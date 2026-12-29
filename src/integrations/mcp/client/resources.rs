//! Model-facing MCP catalog adapters. Lists are always read from the live
//! connection. A previous listing is never a grant for a subsequent lookup.
use super::*;
use nuo_protocol::untrusted::{Origin, frame_with_note};
use nuo_tool_sdk::{ToolContext, ToolError, ToolOutput};

#[derive(Debug, Clone, Copy)]
enum Endpoint {
    ListResources,
    ReadResource,
    ListPrompts,
    GetPrompt,
}

pub(super) fn reserved(name: &str) -> bool {
    use Endpoint::*;
    [ListResources, ReadResource, ListPrompts, GetPrompt]
        .iter()
        .any(|op| op.name() == name)
}

impl Endpoint {
    fn name(self) -> &'static str {
        match self {
            Self::ListResources => "list_resources",
            Self::ReadResource => "read_resource",
            Self::ListPrompts => "list_prompts",
            Self::GetPrompt => "get_prompt",
        }
    }

    fn method(self) -> &'static str {
        match self {
            Self::ListResources => "resources/list",
            Self::ReadResource => "resources/read",
            Self::ListPrompts => "prompts/list",
            Self::GetPrompt => "prompts/get",
        }
    }

    fn enabled(self, config: &McpServerConfig) -> bool {
        config.admits_tool(self.name())
            && match self {
                Self::ListResources | Self::ReadResource => config.enable_resources,
                Self::ListPrompts | Self::GetPrompt => config.enable_prompts,
            }
    }

    // Apply the target policy before transmitting even a guessed URI/name.
    // Only specified MCP parameters may cross this boundary, never caller _meta.
    fn params(self, config: &McpServerConfig, args: &Value) -> Result<Value, &'static str> {
        if !self.enabled(config) {
            return Err("MCP operation denied");
        }
        let fields = args.as_object().ok_or("expected object")?;
        match self {
            Self::ListResources | Self::ListPrompts => {
                if fields.is_empty() {
                    return Ok(json!({}));
                }
                if fields.len() != 1 || !args["cursor"].is_string() {
                    return Err("invalid MCP cursor");
                }
            }
            Self::ReadResource => {
                if fields.len() != 1
                    || !args["uri"]
                        .as_str()
                        .is_some_and(|uri| config.admits_resource(uri))
                {
                    return Err("MCP resource denied");
                }
            }
            Self::GetPrompt => {
                if !args["name"]
                    .as_str()
                    .is_some_and(|name| config.admits_prompt(name))
                {
                    return Err("MCP prompt denied");
                }
                if fields
                    .keys()
                    .any(|k| !matches!(k.as_str(), "name" | "arguments"))
                    || fields.get("arguments").is_some_and(|value| {
                        !value
                            .as_object()
                            .is_some_and(|map| map.values().all(Value::is_string))
                    })
                {
                    return Err("expected string prompt arguments");
                }
            }
        }
        Ok(args.clone())
    }
}

struct McpEndpoint {
    public_name: String,
    operation: Endpoint,
    server: Arc<McpServer>,
}

pub(super) async fn discover(
    server: &Arc<McpServer>,
    client: &Arc<McpClient>,
    taken: &mut HashSet<String>,
) -> Vec<Arc<dyn Tool>> {
    use Endpoint::*;
    let mut result: Vec<Arc<dyn Tool>> = Vec::new();
    for (family, list, get) in [
        ("resources", ListResources, ReadResource),
        ("prompts", ListPrompts, GetPrompt),
    ] {
        let config = &server.config;
        let supported = match client.supports(family) {
            Some(declared) => declared,
            // Without negotiated capabilities, probe only permitted catalogs.
            None if list.enabled(config) => client
                .request(list.method(), json!({}))
                .await
                .is_ok_and(|page| page[family].is_array()),
            None => false,
        };
        for operation in [list, get] {
            let name = operation.name();
            let public_name = unique_name(
                format!("mcp__{}__{name}", server_namespace(server.name())),
                &format!("{}\0__{name}", server.name()),
                taken,
            );
            if supported && operation.enabled(config) {
                result.push(Arc::new(McpEndpoint {
                    public_name,
                    operation,
                    server: Arc::clone(server),
                }));
            }
        }
    }
    result
}

#[async_trait]
impl Tool for McpEndpoint {
    fn name(&self) -> &str {
        &self.public_name
    }

    fn description(&self) -> &str {
        match self.operation {
            Endpoint::ListResources => {
                "List authorized MCP resources. Pass nextCursor as cursor for another page."
            }
            Endpoint::ReadResource => "Read one authorized MCP resource by URI.",
            Endpoint::ListPrompts => "List authorized MCP prompt templates and their arguments.",
            Endpoint::GetPrompt => {
                "Retrieve a requested prompt as untrusted reference text with optional string arguments."
            }
        }
    }

    fn parameters_schema(&self) -> Value {
        match self.operation {
            Endpoint::ListResources | Endpoint::ListPrompts => json!({
                "type":"object", "properties":{"cursor":{"type":"string"}},
                "additionalProperties":false
            }),
            Endpoint::ReadResource => json!({
                "type":"object", "properties":{"uri":{"type":"string","minLength":1}},
                "required":["uri"], "additionalProperties":false
            }),
            Endpoint::GetPrompt => json!({
                "type":"object", "properties":{
                    "name":{"type":"string","minLength":1},
                    "arguments":{"type":"object","additionalProperties":{"type":"string"}}},
                "required":["name"], "additionalProperties":false
            }),
        }
    }

    fn exposure(&self) -> nuo_tool_sdk::ToolExposure {
        if self.server.defer_tools() {
            nuo_tool_sdk::ToolExposure::Deferred
        } else {
            nuo_tool_sdk::ToolExposure::Direct
        }
    }

    fn timeout(&self) -> Option<Duration> {
        Some(MCP_REQUEST_TIMEOUT)
    }

    async fn execute(&self, ctx: &ToolContext, arguments: Value) -> Result<ToolOutput, ToolError> {
        let config = &self.server.config;
        let params = self
            .operation
            .params(config, &arguments)
            .map_err(|e| ToolError::rejected(self.name(), e))?;
        let method = self.operation.method();
        let response = self
            .server
            .request_endpoint(method, params, &ctx.cancel_token, &mut |p| {
                ctx.emit_progress(p)
            })
            .await
            .map_err(|e| match e {
                McpError::Cancelled => ToolError::cancelled(self.name()),
                _ => ToolError::execution(self.name(), format!("{method} failed")),
            })?;
        project(
            self.operation,
            config,
            &arguments,
            response,
            self.server.name(),
        )
        .map_err(|e| ToolError::execution(self.name(), e))
    }
}

// Keep pagination intact even if every item on this page was filtered out.
fn page(
    config: &McpServerConfig,
    mut response: Value,
    family: &str,
) -> Result<Value, &'static str> {
    let items = response
        .get_mut(family)
        .and_then(Value::as_array_mut)
        .ok_or("missing MCP catalog")?;
    items.retain(|item| match family {
        "resources" => item["uri"]
            .as_str()
            .is_some_and(|uri| config.admits_resource(uri)),
        "prompts" => item["name"]
            .as_str()
            .is_some_and(|name| config.admits_prompt(name)),
        _ => false,
    });
    for item in items.iter_mut() {
        if let Some(fields) = item.as_object_mut() {
            // Project documented fields only. In particular, never copy
            // private metadata from a listing or its argument descriptors.
            fields.retain(|key, value| match key.as_str() {
                "name" | "title" | "description" => value.is_string(),
                "uri" | "mimeType" if family == "resources" => value.is_string(),
                "size" if family == "resources" => value.is_u64(),
                "arguments" if family == "prompts" => {
                    let Some(arguments) = value.as_array_mut() else {
                        return false;
                    };
                    arguments.retain_mut(|arg| {
                        let Some(fields) = arg.as_object_mut() else {
                            return false;
                        };
                        fields.retain(|k, v| match k.as_str() {
                            "name" | "title" | "description" => v.is_string(),
                            "required" => v.is_boolean(),
                            _ => false,
                        });
                        fields.contains_key("name")
                    });
                    true
                }
                _ => false,
            });
        }
    }
    let mut result = json!({(family): items});
    if let Some(cursor) = response.get("nextCursor") {
        result["nextCursor"] = json!(cursor.as_str().ok_or("invalid MCP cursor")?);
    }
    Ok(result)
}

fn project(
    op: Endpoint,
    config: &McpServerConfig,
    args: &Value,
    response: Value,
    server: &str,
) -> Result<ToolOutput, &'static str> {
    let data = match op {
        Endpoint::ListResources => page(config, response, "resources")?,
        Endpoint::ListPrompts => page(config, response, "prompts")?,
        Endpoint::ReadResource => {
            let parts = response["contents"]
                .as_array()
                .ok_or("missing resource contents")?;
            if parts.is_empty()
                || parts.iter().any(|part| {
                    part["uri"] != args["uri"]
                        || !part["uri"]
                            .as_str()
                            .is_some_and(|uri| config.admits_resource(uri))
                        || part["text"].is_string() == part["blob"].is_string()
                })
            {
                return Err("invalid or unauthorized MCP resource response");
            }
            return Ok(render_resource_result(&response));
        }
        Endpoint::GetPrompt => {
            // A prompt is data inside one tool reply, never an instruction or
            // an injected chat turn. Do not accept embedded resources, which
            // would bypass the role's separate read_resource permission.
            let messages = response["messages"]
                .as_array()
                .ok_or("missing prompt messages")?;
            let mut text = Vec::new();
            for message in messages {
                let role = message["role"].as_str().ok_or("missing prompt role")?;
                let content = &message["content"];
                if !matches!(role, "user" | "assistant") || content["type"] != "text" {
                    return Err("only user and assistant text prompts are supported");
                }
                let body = content["text"].as_str().ok_or("missing prompt text")?;
                text.push(json!({"role":role,"content":{"type":"text","text":body}}));
            }
            json!({"messages":text})
        }
    };
    let note = format!("{} on MCP server `{server}`", op.method());
    let content = frame_with_note(Origin::Mcp, &note, &data.to_string());
    Ok(ToolOutput::structured(content, data))
}

#[cfg(test)]
mod tests;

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
