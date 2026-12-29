//! Bounded, single-use subset of stdio v2 for isolated computation.
//! Only the reviewed schema's inputs cross the boundary. No guest frame can
//! request a host service or claim to have changed files, run jobs, or spent
//! tokens on behalf of this session.

use super::*;
use nuo_tool_sdk::plugin_protocol::ToolScopeRule;
use nuo_tool_sdk::{BuiltinTool, EffectClass, InputContract, RiskProfile, ToolExposure};
use serde::Deserialize;

pub(super) const FRAME_LIMIT: usize = 64 * 1024;
const TEXT_LIMIT: usize = 16 * 1024;
const INVALID: &str = "invalid isolated tool response";

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Reply {
    Response {
        id: u64,
        status: Success,
        result: Answer,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Success {
    Ok,
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Answer {
    Initialize {
        protocol_version: u32,
        tools: Box<[ToolDescriptor; 1]>,
    },
    Execute {
        output: Output,
    },
}

#[derive(Deserialize)]
enum Output {
    Text(String),
}

/// Use a positive grammar for untrusted input. In particular, do not
/// deserialize arbitrary ToolOutputs or forward peer error messages.
pub(super) fn decode(line: &str) -> Result<Frame, String> {
    if line.len() > FRAME_LIMIT {
        return Err(INVALID.into());
    }
    let Reply::Response {
        id,
        status: Success::Ok,
        result,
    } = serde_json::from_str(line).map_err(|_| INVALID)?;
    let result = match (id, result) {
        (
            0,
            Answer::Initialize {
                protocol_version,
                tools,
            },
        ) if valid(&tools[0]) => {
            let [tool] = *tools;
            Response::Initialize {
                protocol_version,
                tools: vec![tool],
            }
        }
        (
            1,
            Answer::Execute {
                output: Output::Text(text),
            },
        ) if text.len() <= TEXT_LIMIT
            && !text
                .chars()
                .any(|c| c.is_control() && !matches!(c, '\n' | '\t')) =>
        {
            Response::Execute {
                output: ToolOutput::Text(text),
            }
        }
        _ => return Err(INVALID.into()),
    };
    Ok(Frame::Response {
        id,
        outcome: ToolHostOutcome::Ok { result },
    })
}

fn valid(d: &ToolDescriptor) -> bool {
    BuiltinTool::from_name(&d.name).is_none()
        && nuo_protocol::is_valid_tool_name(&d.name)
        && !d.description.trim().is_empty()
        && d.description.len() <= 256
        && !d.description.chars().any(char::is_control)
        && d.risk_profile == RiskProfile::ReadOnly
        && d.effect_class == EffectClass::None
        && d.exposure == ToolExposure::Direct
        && d.aliases.is_empty()
        && d.variant.is_empty()
        && d.scopes.is_empty()
        && d.capability_tags.is_empty()
        && d.scope_rule == ToolScopeRule::None
        && d.availability == ToolAvailabilityRule::Always
        && d.timeout_rule == ToolTimeoutRule::Fixed
        && d.timeout_ms.is_none()
        && !d.path_bound
        && !d.requires_user
        && !d.requires_vision
        && !d.spawns_subagent
        && !d.affects_control_flow
        && !d.supports_preview
        && !d.supports_cancel
        && !d.speculative_safe
        && d.output_schema.is_none()
        && d.presentation.is_none()
        && d.extensions.is_empty()
        && flat_schema(&d.parameters_schema)
}

// No external references, embedded instructions, regexes or open-ended
// objects. The regular SDK validator handles the accepted primitive types.
fn flat_schema(schema: &Value) -> bool {
    let Some(fields) = schema["properties"].as_object() else {
        return false;
    };
    schema["type"] == "object"
        && schema["additionalProperties"] == false
        && schema.as_object().is_some_and(|obj| {
            obj.keys().all(|k| {
                matches!(
                    k.as_str(),
                    "type" | "properties" | "required" | "additionalProperties"
                )
            })
        })
        && fields.len() <= 16
        && fields.iter().all(|(key, field)| {
            key.len() <= 64
                && nuo_protocol::is_valid_tool_name(key)
                && field.as_object().is_some_and(|obj| obj.len() == 1)
                && matches!(
                    field["type"].as_str(),
                    Some("integer" | "number" | "boolean" | "string")
                )
        })
        && schema.get("required").is_none_or(|required| {
            required.as_array().is_some_and(|names| {
                names.len() <= fields.len()
                    && names
                        .iter()
                        .all(|n| n.as_str().is_some_and(|s| fields.contains_key(s)))
            })
        })
        && nuo_tool_sdk::compile_schema_cached(schema).is_ok()
}

fn execute_request(tool: &ToolDescriptor, arguments: &Value) -> Result<Frame, String> {
    nuo_tool_sdk::compile_schema_cached(&tool.parameters_schema)
        .and_then(|schema| schema.validate(arguments))
        .map_err(|_| "invalid isolated tool arguments")?;
    Ok(Frame::Request {
        id: 1,
        method: Request::Execute {
            call_id: "isolated".into(),
            tool: tool.name.clone(),
            arguments: arguments.clone(),
            context: ToolInvocationMeta::default(),
            input: InputContract::Sealed,
        },
    })
}

impl MountedTool {
    pub(super) async fn invoke_isolated(
        &self,
        ctx: &ToolContext,
        call: ToolInvocation<'_>,
    ) -> Result<ToolOutput, String> {
        if call.input != InputContract::Sealed {
            return Err("isolated tool cannot accept interactive or prefilled input".into());
        }
        // Bound queueing and both directions of IO. Cancellation drops the
        // process, including a child stalled before the initial handshake.
        tokio::select! {
            biased;
            _ = ctx.cancel_token.cancelled() => Err("cancelled".into()),
            outcome = timeout(INIT_TIMEOUT, self.single_call(call.arguments)) =>
                outcome.map_err(|_| "isolated tool timed out")?,
        }
    }

    async fn single_call(&self, arguments: &Value) -> Result<ToolOutput, String> {
        let _slot = self.broker.io.lock().await;
        self.broker.check_admission().await?;
        let request = execute_request(&self.descriptor, arguments)?;
        let (mut process, tools) = Process::open(&self.broker.exe).await?;
        let [tool] = tools.as_slice() else {
            return Err(INVALID.into());
        };
        if !process.output.read_buffer().is_empty()
            || tool.description != self.descriptor.description
            || tool.parameters_schema != self.descriptor.parameters_schema
        {
            return Err("isolated tool descriptor changed".into());
        }
        self.broker.check_admission().await?;
        process.send(request).await?;
        let Frame::Response {
            id: 1,
            outcome:
                ToolHostOutcome::Ok {
                    result: Response::Execute { output },
                },
        } = process.read().await?
        else {
            return Err(INVALID.into());
        };
        // Do not accept a successful first line followed by unsolicited
        // commands, a failed process or an unbounded stream of output.
        drop(process.input);
        if process.output.next().await.is_some()
            || !process.child.wait().await.is_ok_and(|s| s.success())
        {
            return Err(INVALID.into());
        }
        self.broker.check_admission().await?;
        Ok(output)
    }
}

#[cfg(test)]
mod tests;
