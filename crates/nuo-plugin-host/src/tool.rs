//! Host-side runtime for installed native stdio Tool Plugins.
//!
//! Trusted packages run once per session. Isolated packages run a fresh
//! process for every call with a restricted subset of `nuo-tool-host-v2`.
//! The host builds its `Tool` adapters
//! strictly from the `Initialize` descriptors; no concrete tool crate is linked
//! into the runtime. Admission and package digest are re-checked before every
//! execution, so revoking or changing an installed package fails closed.

mod isolated;

use crate::lifecycle::{self, Executable};
use futures::StreamExt;
use nuo_protocol::{
    PluginConfigSchema, PluginKind, SharedAdditionalRoots, SharedConfinement, SharedPluginConfig,
};
use nuo_tool_sdk::plugin_protocol::{
    TOOL_HOST_PROTOCOL_VERSION, ToolAvailabilityRule, ToolDescriptor, ToolHostFrame as Frame,
    ToolHostNotification, ToolHostOutcome, ToolHostRequest as Request,
    ToolHostResponse as Response, ToolInvocationMeta, ToolTimeoutRule,
};
use nuo_tool_sdk::{
    InputPrompt, PreviewResult, ScopeTarget, Tool, ToolAccesses, ToolContext, ToolError,
    ToolInvocation, ToolOutput, ToolScope, ToolSet, ToolStream, VirtualFileResolver,
};
use serde_json::Value;
use std::{path::PathBuf, process::Stdio, sync::Arc, time::Duration};
use tokio::{
    io::AsyncWriteExt,
    process::{Child, ChildStdin, ChildStdout, Command},
    sync::{Mutex, MutexGuard},
    time::timeout,
};
use tokio_util::codec::{FramedRead, LinesCodec};

const INIT_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_FRAME_BYTES: usize = 32 * 1024 * 1024;

/// Session-local context handed to mounted Tool Plugins.
#[derive(Clone)]
pub struct ToolPluginSession {
    pub database: nuo_persistence::db::PersistenceHandle,
    pub workspace: PathBuf,
    pub id: String,
    pub roots: SharedAdditionalRoots,
    pub confinement: SharedConfinement,
    /// Resolved configuration of every plugin that declares a schema. A
    /// plugin receives only its own entry, and only when its manifest grants
    /// the `config` permission.
    pub plugin_config: SharedPluginConfig,
    pub resolver: Arc<dyn VirtualFileResolver>,
}

struct Process {
    child: Child,
    input: ChildStdin,
    output: FramedRead<ChildStdout, LinesCodec>,
    isolated: bool,
}

fn err(error: impl std::fmt::Display) -> String {
    error.to_string()
}

impl Process {
    async fn send(&mut self, frame: Frame) -> Result<(), String> {
        let mut bytes = serde_json::to_vec(&frame).map_err(err)?;
        if self.isolated && bytes.len() > isolated::FRAME_LIMIT {
            return Err("isolated tool request too large".into());
        }
        bytes.push(b'\n');
        self.input.write_all(&bytes).await.map_err(err)
    }

    async fn read(&mut self) -> Result<Frame, String> {
        let line = self
            .output
            .next()
            .await
            .ok_or("tool plugin process closed")?
            .map_err(err)?;
        if self.isolated {
            return isolated::decode(&line);
        }
        serde_json::from_str(&line).map_err(|_| "invalid tool plugin frame".to_owned())
    }

    fn spawn_trusted(exe: &Executable) -> Result<Child, String> {
        let mut command = Command::new(&exe.path);
        let package_dir = exe
            .path
            .parent()
            .and_then(|bin| bin.parent())
            .ok_or("invalid executable directory")?;
        command
            .current_dir(package_dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        for key in ["NUO_TOKEN", "NUO_HOME", "NUO_SERVER_TOKEN"] {
            command.env_remove(key);
        }
        command.spawn().map_err(err)
    }

    async fn open(exe: &Executable) -> Result<(Self, Vec<ToolDescriptor>), String> {
        let isolated = exe.package.isolated();
        let (mut child, limit) = if isolated {
            (
                nuo_host::isolated_tool::spawn(&exe.path)?,
                isolated::FRAME_LIMIT,
            )
        } else {
            (Self::spawn_trusted(exe)?, MAX_FRAME_BYTES)
        };
        let input = child.stdin.take().ok_or("missing tool plugin stdin")?;
        let output = FramedRead::new(
            child.stdout.take().ok_or("missing tool plugin stdout")?,
            LinesCodec::new_with_max_length(limit),
        );
        let mut io = Self {
            child,
            input,
            output,
            isolated,
        };
        io.send(Frame::Request {
            id: 0,
            method: Request::Initialize {
                protocol_version: TOOL_HOST_PROTOCOL_VERSION,
            },
        })
        .await?;
        let frame = timeout(INIT_TIMEOUT, io.read())
            .await
            .map_err(|_| "tool plugin initialize timed out".to_string())??;
        let Frame::Response {
            id: 0,
            outcome:
                ToolHostOutcome::Ok {
                    result:
                        Response::Initialize {
                            protocol_version,
                            tools,
                        },
                },
        } = frame
        else {
            return Err("stdio v2 negotiation failed".into());
        };
        if protocol_version != TOOL_HOST_PROTOCOL_VERSION {
            return Err("tool plugin selected an unsupported protocol version".into());
        }
        let mut declared: Vec<String> =
            serde_json::from_value(exe.package.manifest["provides"]["tools"].clone())
                .map_err(err)?;
        declared.sort();
        let mut actual: Vec<String> = tools.iter().map(|d| d.name.clone()).collect();
        actual.sort();
        if actual != declared {
            return Err("tool plugin returned an inventory that disagrees with tool.toml".into());
        }
        Ok((io, tools))
    }
}

struct Broker {
    exe: Arc<Executable>,
    session: ToolPluginSession,
    io: Mutex<Option<Process>>,
    /// The session retains these adapters even after a cancelled read kills
    /// the process. A new process must still opt into receiving prompts.
    readers: std::collections::HashSet<String>,
    /// The package's declared configuration schema, when it has one. Parsed
    /// once at mount from the admitted manifest; readiness and timeout rules
    /// are evaluated against it and the live resolved configuration.
    config_schema: Option<PluginConfigSchema>,
}

fn describe_call(
    plugin_id: &str,
    permissions: &Value,
    session: &ToolPluginSession,
    ctx: &ToolContext,
) -> ToolInvocationMeta {
    let mut roots = ctx
        .workspace_roots
        .clone()
        .unwrap_or_else(|| vec![session.workspace.clone()]);
    for path in session.roots.snapshot() {
        if !roots.contains(&path) {
            roots.push(path);
        }
    }
    // The plugin's own schema decides what these keys mean; the host forwards
    // the resolved map verbatim and never inspects a field.
    let plugin_config =
        (permissions["config"] == true).then(|| session.plugin_config.get(plugin_id).wire());
    ToolInvocationMeta {
        session_id: Some(session.id.clone()),
        workspace_roots: roots,
        confined: session.confinement.is_confined(),
        plugin_config,
        has_vfs_host: permissions["fs_read"] == true,
    }
}

impl Broker {
    async fn check_admission(&self) -> Result<(), String> {
        let exe = Arc::clone(&self.exe);
        tokio::task::spawn_blocking(move || exe.check())
            .await
            .map_err(err)??;
        Ok(())
    }

    async fn open_process(&self) -> Result<Process, String> {
        let (process, descriptors) = timeout(INIT_TIMEOUT, Process::open(&self.exe))
            .await
            .map_err(|_| "tool plugin restart timed out".to_string())??;
        // Process::open has already matched the complete inventory by name.
        let permissions = &self.exe.package.manifest["permissions"];
        if descriptors
            .iter()
            .any(|d| self.readers.contains(&d.name) && !local_reader(d, permissions))
        {
            return Err("local reader eligibility changed on restart".into());
        }
        Ok(process)
    }

    async fn checkout(&self) -> Result<(MutexGuard<'_, Option<Process>>, Process), String> {
        let mut slot = match self.io.try_lock() {
            Ok(slot) => slot,
            Err(_) => {
                // Refuse an already revoked package before waiting on a busy plugin.
                self.check_admission().await?;
                self.io.lock().await
            }
        };
        // A grant or package can change in the queue. Executable::check reads
        // files and the trust store only, with no dependency on this slot.
        self.check_admission().await?;
        let process = match slot.take() {
            Some(process) => process,
            None => {
                let process = self.open_process().await?;
                // Initialize can itself take seconds. No session data has
                // been sent yet.
                self.check_admission().await?;
                process
            }
        };
        Ok((slot, process))
    }

    async fn dispatch(
        &self,
        ctx: &ToolContext,
        id: u64,
        build: impl FnOnce(ToolInvocationMeta) -> Request,
    ) -> Result<(MutexGuard<'_, Option<Process>>, Process), String> {
        if self.exe.package.isolated() {
            return Err("isolated tool requires a single-use call".into());
        }
        // Keep the slot until the caller returns the process after a matching
        // response. Dropping a partially used process forces a fresh handshake.
        let (slot, mut process) = tokio::select! {
            biased;
            _ = ctx.cancel_token.cancelled() => return Err("cancelled".into()),
            result = self.checkout() => result?,
        };
        let context = describe_call(
            &self.exe.package.id,
            &self.exe.package.manifest["permissions"],
            &self.session,
            ctx,
        );
        process
            .send(Frame::Request {
                id,
                method: build(context),
            })
            .await?;
        Ok((slot, process))
    }
}

struct MountedTool {
    broker: Arc<Broker>,
    descriptor: ToolDescriptor,
}

impl MountedTool {
    async fn request_preview(
        &self,
        ctx: &ToolContext,
        arguments: &Value,
    ) -> Result<Response, String> {
        let expect_id = 3;
        let (mut slot, mut process) = self
            .broker
            .dispatch(ctx, expect_id, |context| Request::Preview {
                tool: self.name().to_string(),
                arguments: arguments.clone(),
                context,
            })
            .await?;
        let permissions = &self.broker.exe.package.manifest["permissions"];
        let session = &self.broker.session;
        loop {
            let frame = tokio::select! {
                frame = process.read() => frame?,
                _ = ctx.cancel_token.cancelled() => {
                    return Err("cancelled".into());
                }
            };
            match frame {
                Frame::Response { id, outcome } if id == expect_id => {
                    *slot = Some(process);
                    return match outcome {
                        ToolHostOutcome::Ok { result } => Ok(result),
                        ToolHostOutcome::Err { error } => Err(error.message),
                    };
                }
                Frame::Notification { .. } => {}
                Frame::Request { id, method } => {
                    let result = match method {
                        Request::ResolveVirtual { path, .. }
                            if permissions["fs_read"] == true
                                && nuo_tool_sdk::is_virtual_path(&path) =>
                        {
                            Response::ResolveVirtual {
                                text: session.resolver.resolve_virtual(&path).await,
                            }
                        }
                        _ => return Err("ungranted tool callback".into()),
                    };
                    process
                        .send(Frame::Response {
                            id,
                            outcome: ToolHostOutcome::Ok { result },
                        })
                        .await?;
                }
                Frame::Response { .. } => return Err("unexpected tool response".into()),
            }
        }
    }

    async fn invoke(
        &self,
        ctx: &ToolContext,
        call: ToolInvocation<'_>,
        stream: &mut (dyn FnMut(ToolStream) + Send),
    ) -> Result<ToolOutput, String> {
        if self.broker.exe.package.isolated() {
            return self.invoke_isolated(ctx, call).await;
        }
        let call_id = call.call_id.to_string();
        let (mut slot, mut process) = self
            .broker
            .dispatch(ctx, 1, |context| Request::Execute {
                call_id: call_id.clone(),
                tool: self.name().to_string(),
                arguments: call.arguments.clone(),
                context,
                input: call.input.clone(),
            })
            .await?;
        let permissions = &self.broker.exe.package.manifest["permissions"];
        let session = &self.broker.session;

        loop {
            let frame = tokio::select! {
                frame = process.read() => frame?,
                _ = ctx.cancel_token.cancelled() => {
                    let _ = timeout(
                        Duration::from_millis(300),
                        process.send(Frame::Request {
                            id: 2,
                            method: Request::Cancel { call_id: call_id.clone() },
                        }),
                    ).await;
                    let _ = timeout(Duration::from_secs(2), async {
                        loop {
                            match process.read().await {
                                Ok(Frame::Response { id: 1, .. }) | Err(_) => break,
                                Ok(_) => {}
                            }
                        }
                    })
                    .await;
                    return Err("cancelled".into());
                }
            };
            match frame {
                Frame::Response { id: 1, outcome } => {
                    *slot = Some(process);
                    return match outcome {
                        ToolHostOutcome::Ok {
                            result: Response::Execute { output },
                        } => Ok(output),
                        ToolHostOutcome::Err { error } => Err(error.message),
                        _ => Err("unexpected execution result".into()),
                    };
                }
                Frame::Notification {
                    method:
                        ToolHostNotification::Stream {
                            call_id: id,
                            stream: event,
                        },
                } if id == call_id => stream(event),
                Frame::Request { id, method } => {
                    let result = match method {
                        Request::ResolveVirtual { call_id: c, path }
                            if c == call_id
                                && permissions["fs_read"] == true
                                && nuo_tool_sdk::is_virtual_path(&path) =>
                        {
                            Response::ResolveVirtual {
                                text: session.resolver.resolve_virtual(&path).await,
                            }
                        }
                        Request::RequestInput {
                            call_id: c,
                            command,
                            prompt,
                            secret,
                        } if c == call_id && permissions["exec"] == true => {
                            if call.arguments["command"] != command {
                                return Err("unmatched input request".into());
                            }
                            let reply = match call.input_handler {
                                Some(handler) => {
                                    tokio::select! {
                                        reply = handler.resolve(InputPrompt { command, prompt, secret }) => reply,
                                        _ = ctx.cancel_token.cancelled() => None,
                                    }
                                }
                                None => None,
                            };
                            Response::RequestInput { reply }
                        }
                        _ => return Err("ungranted tool callback".into()),
                    };
                    process
                        .send(Frame::Response {
                            id,
                            outcome: ToolHostOutcome::Ok { result },
                        })
                        .await?;
                }
                _ => return Err("unexpected tool frame".into()),
            }
        }
    }
}

#[async_trait::async_trait]
impl Tool for MountedTool {
    fn package(&self) -> Option<(&str, Option<&str>)> {
        let pkg = &self.broker.exe.package;
        Some((&pkg.id, pkg.manifest["version"].as_str()))
    }
    fn allows_delegated_read(&self) -> bool {
        self.descriptor
            .allows_delegated_read(&self.broker.exe.package.manifest["permissions"])
    }
    fn name(&self) -> &str {
        &self.descriptor.name
    }

    fn description(&self) -> &str {
        &self.descriptor.description
    }

    fn parameters_schema(&self) -> Value {
        self.descriptor.parameters_schema.clone()
    }

    fn output_schema(&self) -> Option<Value> {
        self.descriptor.output_schema.clone()
    }

    fn aliases(&self) -> Vec<String> {
        self.descriptor.aliases.clone()
    }

    fn variant(&self) -> &str {
        if self.descriptor.variant.is_empty() {
            "default"
        } else {
            &self.descriptor.variant
        }
    }

    fn risk_profile(&self) -> nuo_tool_sdk::RiskProfile {
        self.descriptor.risk_profile
    }

    fn effect_class(&self) -> nuo_tool_sdk::EffectClass {
        self.descriptor.effect_class
    }

    fn exposure(&self) -> nuo_tool_sdk::ToolExposure {
        self.descriptor.exposure
    }

    fn scopes(&self) -> Vec<ToolScope> {
        self.descriptor.scopes.clone()
    }

    fn is_available(&self) -> bool {
        match &self.descriptor.availability {
            ToolAvailabilityRule::Always => true,
            ToolAvailabilityRule::ConfigReady { group } => {
                let Some(schema) = self.broker.config_schema.as_ref() else {
                    // A package that declares a readiness rule without a
                    // schema can never be ready: failing closed keeps a
                    // mis-declared tool out of the model's reach.
                    return false;
                };
                let config = self
                    .broker
                    .session
                    .plugin_config
                    .get(&self.broker.exe.package.id);
                schema.group_ready(&config, group)
            }
        }
    }

    fn timeout(&self) -> Option<Duration> {
        match &self.descriptor.timeout_rule {
            ToolTimeoutRule::Fixed => self.descriptor.timeout(),
            ToolTimeoutRule::ConfigTimeout { field, grace_ms } => {
                let schema = self.broker.config_schema.as_ref()?;
                let config = self
                    .broker
                    .session
                    .plugin_config
                    .get(&self.broker.exe.package.id);
                schema
                    .bounded_number(&config, field)
                    .map(|secs| Duration::from_secs_f64(secs) + Duration::from_millis(*grace_ms))
            }
        }
    }

    fn requires_user(&self) -> bool {
        self.descriptor.requires_user
    }

    fn display(&self) -> Option<nuo_tool_sdk::ToolDisplaySpec> {
        self.descriptor.presentation.clone()
    }

    fn requires_vision(&self) -> bool {
        self.descriptor.requires_vision
    }

    fn spawns_subagent(&self) -> bool {
        self.descriptor.spawns_subagent
    }

    fn affects_control_flow(&self) -> bool {
        self.descriptor.affects_control_flow
    }

    fn supports_cooperative_cancel(&self) -> bool {
        self.descriptor.supports_cancel
    }

    fn scope_target(&self, arguments: &Value) -> ScopeTarget {
        self.descriptor.scope_target(arguments)
    }

    fn accesses(&self, arguments: &Value) -> ToolAccesses {
        self.descriptor.accesses(arguments)
    }

    async fn preview(&self, arguments: &Value) -> Option<PreviewResult> {
        if !self.descriptor.supports_preview {
            return None;
        }
        match self
            .request_preview(&ToolContext::default(), arguments)
            .await
        {
            Ok(Response::Preview { preview }) => preview,
            Ok(_) => None,
            Err(error) => {
                tracing::warn!(tool = %self.name(), %error, "tool plugin preview failed");
                None
            }
        }
    }

    async fn execute(
        &self,
        ctx: &ToolContext,
        arguments: Value,
    ) -> nuo_tool_sdk::Result<ToolOutput> {
        self.execute_streaming(
            ctx,
            ToolInvocation {
                call_id: &ctx.call_id,
                arguments: &arguments,
                input: Default::default(),
                input_handler: None,
            },
            Box::new(|_| {}),
            &mut |_| {},
        )
        .await
    }

    async fn execute_streaming<'a>(
        &self,
        ctx: &ToolContext,
        call: ToolInvocation<'a>,
        _events: Box<dyn FnMut(nuo_tool_sdk::events::SubagentEvent) + Send + 'a>,
        stream: &mut (dyn FnMut(ToolStream) + Send + 'a),
    ) -> nuo_tool_sdk::Result<ToolOutput> {
        self.invoke(ctx, call, stream)
            .await
            .map(|mut output| {
                if let ToolOutput::View { view, .. } = &mut output {
                    let declared = self
                        .descriptor
                        .presentation
                        .as_ref()
                        .and_then(|p| p.ui.as_ref());
                    if view.contract.as_ref() != declared.map(|ui| &ui.contract) {
                        view.contract = None;
                    }
                }
                output
            })
            .map_err(|error| {
                if ctx.is_cancelled() {
                    ToolError::cancelled(self.name())
                } else {
                    ToolError::execution(self.name(), error)
                }
            })
    }
}

/// Mount every installed, admitted Tool Plugin for one session.
///
/// Packages are scanned from `$XDG_CONFIG_HOME/nuo-server/tools/`, independently of the
/// role registry; the active role narrows visibility through `ToolSelection`.
/// A package that fails Admission, initialization, or descriptor validation is
/// skipped with a warning, never partially mounted.
pub async fn mount(
    session: ToolPluginSession,
) -> (ToolSet, std::collections::HashMap<String, Arc<dyn Tool>>) {
    let mut readers = std::collections::HashMap::new();
    let root = lifecycle::root(PluginKind::Tool);
    let Ok(entries) = std::fs::read_dir(&root) else {
        return (ToolSet::default(), readers);
    };
    let mut ids: Vec<String> = entries
        .filter_map(Result::ok)
        .filter(|entry| entry.path().join("tool.toml").is_file())
        .filter_map(|entry| entry.file_name().to_str().map(str::to_string))
        .filter(|id| nuo_protocol::is_valid_agent_definition_id(id))
        .collect();
    ids.sort();
    let mut tools = ToolSet::default();
    let mut reserved = std::collections::HashSet::new();
    let mut isolated_tools = Vec::new();
    for id in ids {
        let exe = match Executable::open(&session.database, &id) {
            Ok(exe) => exe,
            Err(error) => {
                tracing::warn!(%id, %error, "tool plugin unavailable; skipped");
                continue;
            }
        };
        let (process, descriptors) = match timeout(INIT_TIMEOUT, Process::open(&exe)).await {
            Ok(Ok(result)) => result,
            Ok(Err(error)) => {
                tracing::warn!(%id, %error, "tool plugin initialize failed; skipped");
                continue;
            }
            Err(_) => {
                tracing::warn!(%id, "tool plugin initialize timed out; skipped");
                continue;
            }
        };
        let isolated = exe.package.isolated();
        let config_schema = match lifecycle::config_schema(&exe.package.manifest) {
            Ok(Some(_)) if isolated => continue,
            Ok(schema) => schema,
            Err(error) => {
                tracing::warn!(%id, %error, "tool plugin schema invalid; skipped");
                continue;
            }
        };
        if let Some(schema) = &config_schema {
            // A package installed after the session bootstrapped has no entry
            // in the shared handle yet; seed its schema defaults so the plugin
            // never runs on a half-empty map. Seeding keeps revision 0, which
            // is the revision a settings client reads for it.
            session.plugin_config.ensure(
                &id,
                nuo_protocol::PluginRuntimeConfig {
                    values: schema.defaults(),
                    secrets: std::collections::BTreeMap::new(),
                },
            );
        }
        let broker = Arc::new(Broker {
            readers: descriptors
                .iter()
                .filter(|d| !isolated && local_reader(d, &exe.package.manifest["permissions"]))
                .map(|d| d.name.clone())
                .collect(),
            exe: Arc::new(exe),
            session: session.clone(),
            // Isolated discovery never keeps a guest alive for later calls.
            io: Mutex::new((!isolated).then_some(process)),
            config_schema,
        });
        for mut descriptor in descriptors {
            if isolated {
                isolated_tools.push(MountedTool {
                    broker: Arc::clone(&broker),
                    descriptor,
                });
                continue;
            }
            reserved.insert(descriptor.name.clone());
            reserved.extend(descriptor.aliases.iter().cloned());
            // Initialize cannot add or redirect installation suggestions.
            let ui = broker.exe.package.ui.get(&descriptor.name).cloned();
            if descriptor.presentation.is_some() || ui.is_some() {
                descriptor
                    .presentation
                    .get_or_insert_with(Default::default)
                    .ui = ui;
            }
            let reader = broker.readers.contains(&descriptor.name);
            let tool: Arc<dyn Tool> = Arc::new(MountedTool {
                broker: Arc::clone(&broker),
                descriptor,
            });
            if reader {
                readers.insert(format!("{id}/{}", tool.name()), tool.clone());
            }
            tools.insert(tool);
        }
    }
    // Trusted tools and aliases have priority regardless of directory order.
    for tool in isolated_tools {
        if reserved.insert(tool.descriptor.name.clone()) {
            tools.insert(Arc::new(tool));
        }
    }
    (tools, readers)
}

// Automatic calls can receive the current prompt. Require a dedicated contract,
// a target-free local reader and an independently admitted native package.
fn local_reader(d: &ToolDescriptor, permissions: &Value) -> bool {
    d.capability_tags
        .iter()
        .any(|t| t == nuo_tool_sdk::plugin_protocol::LOCAL_RETRIEVAL_V1)
        && d.risk_profile == nuo_tool_sdk::RiskProfile::ReadOnly
        && d.scopes
            .iter()
            .all(|scope| matches!(scope, ToolScope::ReadOnly))
        && d.effect_class == nuo_tool_sdk::EffectClass::None
        && matches!(
            d.scope_rule,
            nuo_tool_sdk::plugin_protocol::ToolScopeRule::None
        )
        && matches!(d.availability, ToolAvailabilityRule::Always)
        && !d.requires_user
        && !d.requires_vision
        && !d.path_bound
        && !d.affects_control_flow
        && !d.spawns_subagent
        && d.speculative_safe
        && nuo_tool_sdk::plugin_protocol::allows_delegated_read_permissions(permissions)
        && permissions["network"] != true
        && permissions["fs_read"] != true
}

#[cfg(all(test, unix))]
mod tests;

#[cfg(test)]
mod retrieval_tests {
    use super::*;
    #[test]
    fn automatic_reader_rejects_conflicting_scopes() {
        let mut descriptor: ToolDescriptor = serde_json::from_value(serde_json::json!({
            "name":"search","description":"fixture","parameters_schema":{},
            "risk_profile":"read_only","effect_class":"none","exposure":"direct",
            "speculative_safe":true,"capability_tags":["retrieval.local.v1"],
            "scopes":["read_only"]
        }))
        .unwrap();
        let confined = serde_json::json!({"confined":true});
        assert!(local_reader(&descriptor, &confined));
        for scope in [
            ToolScope::Workspace,
            ToolScope::Network,
            ToolScope::Execution,
            ToolScope::Collaboration,
        ] {
            descriptor.scopes = vec![ToolScope::ReadOnly, scope];
            assert!(!local_reader(&descriptor, &confined));
        }
    }

    #[test]
    fn automatic_reader_requires_double_opt_in() {
        let mut d: ToolDescriptor = serde_json::from_value(serde_json::json!({
            "name":"search","description":"fixture","parameters_schema":{},
            "risk_profile":"read_only","effect_class":"none","exposure":"direct",
            "speculative_safe":true,"capability_tags":["retrieval.local.v1"]
        }))
        .unwrap();
        let confined = serde_json::json!({"confined":true});
        assert!(local_reader(&d, &confined));
        for grant in ["network", "exec", "fs_read", "fs_write"] {
            let mut permissions = confined.clone();
            permissions[grant] = true.into();
            assert!(!local_reader(&d, &permissions));
        }
        for grant in ["network", "fs_read", "unknown"] {
            let mut permissions = confined.clone();
            permissions[grant] = "true".into();
            assert!(!local_reader(&d, &permissions));
        }
        d.requires_user = true;
        assert!(!local_reader(&d, &confined));
        d.requires_user = false;
        d.capability_tags.clear();
        assert!(!local_reader(&d, &confined));
    }
}
