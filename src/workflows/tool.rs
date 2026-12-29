//! Workflow-as-a-Tool (`run_workflow`): exposes explicitly owner-granted
//! workflow revisions to interactive root sessions.
//!
//! Security invariants:
//! - Disabled and unmounted unless `[collaboration].workflows` explicitly grants
//!   at least one installed revision.
//! - Subagents never receive host tools (`Origin::Host`), making recursion
//!   structurally impossible.
//! - Ambiguous logical workflow IDs (multiple installed revisions with the same
//!   ID) fail closed; the owner must pin the exact 64-character SHA-256 digest.
//! - Every invocation re-opens the pinned digest from disk and revalidates
//!   every role declared by the workflow against the session's live spawn grants
//!   and tamper digests before running.

use super::runner::{
    MAX_WORKFLOW_TASKS, MAX_WORKFLOW_TIMEOUT_SECS, WorkflowExecutor, WorkflowRunOutput,
    WorkflowRunRequest, WorkflowRunner,
};
use async_trait::async_trait;
use futures::future::BoxFuture;
use nuo_persistence::config::CollaborationConfig;
use nuo_plugin_host::app::{Package, inventory, preset_defaults};
use nuo_protocol::plugin::runtime::WorkflowOutcome;
use nuo_tool_sdk::{
    RiskProfile, Tool, ToolContext, ToolOutput, UiKeyValue, UiNode, UiTone, UiView,
    sanitize_single_line,
};
use serde_json::{Map, Value, json};
use std::{collections::HashSet, sync::Arc, time::Duration};

const DEFAULT_TIMEOUT_SECS: u64 = 180;
const MIN_TIMEOUT_SECS: u64 = 10;

// Only omission selects the default. A malformed limit must never silently
// raise the requested task budget or extend the caller's deadline.
fn execution_limits(args: &Value, default_tasks: u32) -> Result<(u32, u64), String> {
    let tasks = match args.get("max_tasks") {
        None => default_tasks,
        Some(value) => value
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .filter(|n| (1..=MAX_WORKFLOW_TASKS).contains(n))
            .ok_or_else(|| {
                format!("max_tasks must be an integer between 1 and {MAX_WORKFLOW_TASKS}")
            })?,
    };
    let timeout = match args.get("timeout_secs") {
        None => DEFAULT_TIMEOUT_SECS,
        Some(value) => value
            .as_u64()
            .filter(|n| (MIN_TIMEOUT_SECS..=MAX_WORKFLOW_TIMEOUT_SECS).contains(n))
            .ok_or_else(|| {
                format!(
                    "timeout_secs must be an integer between {MIN_TIMEOUT_SECS} and {MAX_WORKFLOW_TIMEOUT_SECS}"
                )
            })?,
    };
    Ok((tasks, timeout))
}

/// One owner-granted workflow revision pinned to its exact content digest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AuthorizedWorkflow {
    pub id: String,
    pub digest: String,
    pub version: String,
    pub description: String,
    pub roles: Vec<String>,
    pub default_max_tasks: u32,
    pub default_pages: Vec<String>,
    pub default_settings: Value,
}

/// Resolve `[collaboration].workflows` into exact digest-pinned authorizations.
///
/// Invalid, missing, or ambiguous entries are skipped with a warning (fail-closed)
/// so one bad grant never leaks an unintended revision or breaks unrelated grants.
pub(crate) fn resolve_workflow_grants(grants: &[String]) -> Vec<AuthorizedWorkflow> {
    if grants.is_empty() {
        return Vec::new();
    }
    let revisions = match inventory() {
        Ok(list) => list,
        Err(error) => {
            tracing::warn!(%error, "could not read installed workflow inventory");
            Vec::new()
        }
    };
    let mut resolved = Vec::new();
    let mut seen_digests = HashSet::new();

    for raw in grants {
        let grant = raw.trim();
        if !CollaborationConfig::valid_workflow_grant(grant) {
            tracing::warn!(workflow = %grant, "ignoring invalid workflow grant");
            continue;
        }
        let is_digest = grant.len() == 64
            && grant
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase());

        let authorized = if is_digest {
            if let Some(rev) = revisions.iter().find(|r| r.digest == grant) {
                build_from_revision(rev)
            } else {
                build_from_legacy_digest(grant)
            }
        } else {
            let matches: Vec<_> = revisions
                .iter()
                .filter(|r| r.manifest.id == grant)
                .collect();
            match matches.as_slice() {
                [] => {
                    tracing::warn!(workflow = %grant, "granted workflow is not installed");
                    None
                }
                [single] => build_from_revision(single),
                many => {
                    tracing::warn!(
                        workflow = %grant,
                        revisions = many.len(),
                        "workflow grant is ambiguous across multiple installed revisions; pin the exact 64-char SHA-256 digest"
                    );
                    None
                }
            }
        };

        if let Some(item) = authorized
            && seen_digests.insert(item.digest.clone())
        {
            resolved.push(item);
        }
    }
    resolved
}

fn build_from_revision(rev: &nuo_protocol::plugin::bundle::Revision) -> Option<AuthorizedWorkflow> {
    let pkg = match Package::open(&rev.digest) {
        Ok(pkg) => pkg,
        Err(error) => {
            tracing::warn!(digest = %rev.digest, %error, "skipping unreadable workflow revision");
            return None;
        }
    };
    let defaults = match preset_defaults(&rev.digest) {
        Ok(d) => d,
        Err(error) => {
            tracing::warn!(digest = %rev.digest, %error, "skipping workflow with invalid preset defaults");
            return None;
        }
    };
    let min_tasks = u32::try_from(pkg.manifest.roles.len()).unwrap_or(1).max(1);
    let (default_max_tasks, default_settings, default_pages) = match defaults {
        Some(preset) => (
            preset.max_tasks.max(min_tasks).clamp(1, MAX_WORKFLOW_TASKS),
            preset.settings,
            preset.pages,
        ),
        None => (
            min_tasks.max(4).clamp(1, MAX_WORKFLOW_TASKS),
            Value::Null,
            Vec::new(),
        ),
    };
    let description = rev
        .manifest
        .description
        .clone()
        .unwrap_or_else(|| rev.manifest.name.clone());
    Some(AuthorizedWorkflow {
        id: pkg.manifest.id,
        digest: pkg.digest,
        version: pkg.manifest.version,
        description,
        roles: pkg.manifest.roles,
        default_max_tasks,
        default_pages,
        default_settings,
    })
}

fn build_from_legacy_digest(digest: &str) -> Option<AuthorizedWorkflow> {
    let pkg = match Package::open(digest) {
        Ok(pkg) => pkg,
        Err(error) => {
            tracing::warn!(%digest, %error, "granted workflow digest is unavailable");
            return None;
        }
    };
    let min_tasks = u32::try_from(pkg.manifest.roles.len()).unwrap_or(1).max(1);
    Some(AuthorizedWorkflow {
        id: pkg.manifest.id.clone(),
        digest: pkg.digest,
        version: pkg.manifest.version,
        description: format!("Workflow {}", pkg.manifest.id),
        roles: pkg.manifest.roles,
        default_max_tasks: min_tasks.max(4).clamp(1, MAX_WORKFLOW_TASKS),
        default_pages: Vec::new(),
        default_settings: Value::Null,
    })
}

pub(crate) type RoleRevalidator =
    Arc<dyn Fn(String) -> BoxFuture<'static, Result<(), String>> + Send + Sync>;

/// Host tool allowing an interactive root agent to invoke an owner-authorized
/// deterministic workflow on demand.
pub(crate) struct RunWorkflowTool {
    workflows: Vec<AuthorizedWorkflow>,
    description: String,
    executor: Arc<dyn WorkflowExecutor>,
    revalidate_role: RoleRevalidator,
}

impl RunWorkflowTool {
    pub(crate) fn new(
        workflows: Vec<AuthorizedWorkflow>,
        executor: Arc<dyn WorkflowExecutor>,
        revalidate_role: RoleRevalidator,
    ) -> Self {
        let description = build_description(&workflows);
        Self {
            workflows,
            description,
            executor,
            revalidate_role,
        }
    }

    fn resolve_target(&self, requested: &str) -> Result<&AuthorizedWorkflow, String> {
        let trimmed = requested.trim();
        if let Some(exact) = self.workflows.iter().find(|w| w.digest == trimmed) {
            return Ok(exact);
        }
        let matches: Vec<_> = self.workflows.iter().filter(|w| w.id == trimmed).collect();
        match matches.as_slice() {
            [only] => Ok(*only),
            [] => {
                let allowed = self
                    .workflows
                    .iter()
                    .map(|w| format!("{} ({})", w.id, &w.digest[..12]))
                    .collect::<Vec<_>>()
                    .join(", ");
                Err(format!(
                    "workflow '{trimmed}' is not authorized in [collaboration].workflows. Authorized: {allowed}"
                ))
            }
            _ => Err(format!(
                "workflow '{trimmed}' matches multiple authorized revisions; specify the full 64-character digest"
            )),
        }
    }
}

fn build_description(workflows: &[AuthorizedWorkflow]) -> String {
    let mut out = String::from(
        "Run an owner-authorized deterministic workflow (WASM, pipeline, or parallel) on demand and return its host-attested report. Available workflows: ",
    );
    let summary = workflows
        .iter()
        .map(|w| {
            format!(
                "{} v{} [roles: {}] ({})",
                w.id,
                w.version,
                w.roles.join(", "),
                sanitize_single_line(&w.description)
            )
        })
        .collect::<Vec<_>>()
        .join("; ");
    out.push_str(&summary);
    out
}

fn merge_settings(defaults: &Value, overrides: Option<Value>) -> Result<Value, String> {
    let Some(overrides) = overrides else {
        return Ok(defaults.clone());
    };
    let Value::Object(override_map) = overrides else {
        return Err("settings must be a JSON object".into());
    };
    let mut merged = match defaults {
        Value::Object(base) => base.clone(),
        Value::Null => Map::new(),
        _ => return Err("workflow default settings cannot be merged with object overrides".into()),
    };
    for (k, v) in override_map {
        merged.insert(k, v);
    }
    Ok(Value::Object(merged))
}

fn format_model_text(output: &WorkflowRunOutput) -> String {
    let status = if output.success {
        "succeeded"
    } else {
        "failed"
    };
    let mut lines = vec![format!(
        "Workflow `{}` ({status}, {} task(s), {} tokens):",
        output.workflow_id, output.tasks_executed, output.tokens
    )];
    if let Some(structured) = &output.structured {
        let summary_text = structured
            .summary
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let Some(summary) = summary_text {
            lines.push(summary.to_string());
        }
        if !structured.conclusions.is_empty() {
            for conclusion in &structured.conclusions {
                lines.push(format!(
                    "- [{}] {}: {}",
                    conclusion.status.label(),
                    conclusion.key,
                    conclusion.value.as_deref().unwrap_or("(none)")
                ));
            }
        } else if summary_text != Some(output.report.trim()) {
            lines.push(output.report.clone());
        }
    } else {
        lines.push(output.report.clone());
    }
    lines.join("\n")
}

fn build_ui_view(output: &WorkflowRunOutput) -> UiView {
    let outcome = if output.success {
        WorkflowOutcome::Succeeded
    } else {
        WorkflowOutcome::Failed
    };
    if let Some(structured) = &output.structured {
        return structured
            .to_ui_view(&output.workflow_id, Some(output.finished_at), Some(outcome))
            .into_bounded();
    }

    let (badge_label, badge_tone) = if output.success {
        ("succeeded", UiTone::Success)
    } else {
        ("failed", UiTone::Danger)
    };
    let mut meta = vec![
        UiKeyValue::new("Workflow", sanitize_single_line(&output.workflow_id)),
        UiKeyValue::new(
            "Revision",
            output.digest.chars().take(12).collect::<String>(),
        )
        .mono(),
        UiKeyValue::new("Tasks", output.tasks_executed.to_string()).mono(),
    ];
    if output.tools_executed > 0 {
        meta.push(UiKeyValue::new("Tools", output.tools_executed.to_string()).mono());
    }
    meta.extend([
        UiKeyValue::new("Requests", output.requests.to_string()).mono(),
        UiKeyValue::new("Tokens", output.tokens.to_string()).mono(),
        UiKeyValue::new("Outcome", badge_label),
    ]);
    let mut children = vec![
        UiNode::row(
            "badges",
            vec![UiNode::badge("status", badge_label, badge_tone)],
        ),
        UiNode::key_value("meta", meta),
        UiNode::Section {
            id: "report".into(),
            title: "Report".into(),
            subtitle: None,
            collapsible: false,
            default_open: true,
            children: vec![UiNode::markdown("body", output.report.clone())],
        },
    ];
    if !output.findings.is_empty() {
        let items = output
            .findings
            .iter()
            .map(|f| {
                let mut item =
                    nuo_tool_sdk::UiListItem::new(f.key.clone()).with_detail(f.summary.clone());
                if !f.url.is_empty() {
                    item = item.with_badge(f.url.clone());
                }
                item
            })
            .collect();
        children.push(UiNode::Section {
            id: "findings".into(),
            title: "Findings".into(),
            subtitle: None,
            collapsible: false,
            default_open: true,
            children: vec![UiNode::list("finding_items", items)],
        });
    }
    let summary = format!(
        "Workflow {} ({badge_label}, {} task(s))",
        sanitize_single_line(&output.workflow_id),
        output.tasks_executed
    );
    UiView::new(UiNode::column("workflow", children), output.report.clone())
        .with_summary(summary)
        .into_bounded()
}

#[async_trait]
impl Tool for RunWorkflowTool {
    fn name(&self) -> &str {
        "run_workflow"
    }

    fn description(&self) -> &str {
        &self.description
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "workflow": {
                    "type": "string",
                    "description": "Authorized workflow ID or 64-character SHA-256 revision digest."
                },
                "objective": {
                    "type": "string",
                    "description": "Task objective or review prompt passed to the workflow."
                },
                "settings": {
                    "type": "object",
                    "description": "Optional JSON object merged over the workflow's default settings."
                },
                "max_tasks": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": MAX_WORKFLOW_TASKS,
                    "description": "Optional cap on child tasks executed in this workflow run (1..=16)."
                },
                "timeout_secs": {
                    "type": "integer",
                    "minimum": MIN_TIMEOUT_SECS,
                    "maximum": MAX_WORKFLOW_TIMEOUT_SECS,
                    "description": "Optional wall-clock timeout in seconds (10..=600, default 180)."
                }
            },
            "required": ["workflow", "objective"],
            "additionalProperties": false
        })
    }

    fn risk_profile(&self) -> RiskProfile {
        RiskProfile::ReadOnly
    }

    fn spawns_subagent(&self) -> bool {
        true
    }

    fn uses_child_admission(&self) -> bool {
        true
    }

    fn is_available(&self) -> bool {
        !self.workflows.is_empty()
    }

    async fn execute(
        &self,
        ctx: &ToolContext,
        arguments: Value,
    ) -> nuo_tool_sdk::Result<ToolOutput> {
        let workflow_arg = match arguments.get("workflow").and_then(Value::as_str) {
            Some(s) if !s.trim().is_empty() => s,
            _ => {
                return Ok(ToolOutput::error(
                    "missing required string field 'workflow'",
                ));
            }
        };
        let objective = match arguments.get("objective").and_then(Value::as_str) {
            Some(s) if !s.trim().is_empty() => s.to_owned(),
            _ => {
                return Ok(ToolOutput::error(
                    "missing required non-empty string field 'objective'",
                ));
            }
        };
        let target = match self.resolve_target(workflow_arg) {
            Ok(entry) => entry,
            Err(message) => return Ok(ToolOutput::error(message)),
        };
        let (max_tasks, timeout_secs) = match execution_limits(&arguments, target.default_max_tasks)
        {
            Ok(limits) => limits,
            Err(message) => return Ok(ToolOutput::error(message)),
        };

        let digest = target.digest.clone();
        let package = match tokio::task::spawn_blocking(move || Package::open(&digest)).await {
            Ok(Ok(pkg)) => Arc::new(pkg),
            Ok(Err(error)) => {
                return Ok(ToolOutput::error(format!(
                    "authorized workflow '{}' is unavailable or modified on disk: {error}",
                    target.id
                )));
            }
            Err(error) => {
                return Ok(ToolOutput::error(format!(
                    "failed to load workflow '{}': {error}",
                    target.id
                )));
            }
        };

        if let Err(reason) = self.executor.authorize_revision(&package.digest).await {
            return Ok(ToolOutput::error(reason));
        }
        // Pre-flight every role the workflow may invoke before starting a cycle.
        for role in &package.manifest.roles {
            if let Err(reason) = (self.revalidate_role)(role.clone()).await {
                return Ok(ToolOutput::error(format!(
                    "workflow '{}' requires role '{}' which is not authorized or failed verification: {reason}",
                    target.id, role
                )));
            }
        }

        let settings =
            match merge_settings(&target.default_settings, arguments.get("settings").cloned()) {
                Ok(val) => val,
                Err(message) => return Ok(ToolOutput::error(message)),
            };

        let instance = format!(
            "interactive-{}-{}",
            target.id,
            ctx.call_id.chars().take(12).collect::<String>()
        );
        let request = WorkflowRunRequest {
            instance,
            objective,
            settings,
            state: Value::Null,
            max_tasks,
            pages: target.default_pages.clone(),
            timeout: Duration::from_secs(timeout_secs),
        };

        match WorkflowRunner::run(
            package,
            request,
            self.executor.as_ref(),
            ctx.cancel_token.clone(),
        )
        .await
        {
            Ok(output) => {
                let text = format_model_text(&output);
                let view = build_ui_view(&output);
                Ok(ToolOutput::View {
                    text,
                    view,
                    failed: !output.success,
                })
            }
            Err(error) => Ok(ToolOutput::error(format!(
                "workflow '{}' failed: {error}",
                target.id
            ))),
        }
    }
}
