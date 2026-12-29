//! Schedule-independent workflow execution engine.
//!
//! Executes any deterministic workflow package (ABI 1–4 WASM, `pipeline`, or
//! `parallel`) through an injected [`WorkflowExecutor`] without requiring a
//! durable schedule entry, while enforcing action bounds, cancellation,
//! timeout, read-receipt metering, deterministic read-only tool calls,
//! live questions, and `StructuredReport` attestation guarantees.

use super::attestation;
use futures::future::{BoxFuture, join_all};
use nuo_agent::spawn::ScheduledMeter;
use nuo_app_sdk::{Action, Event, Finding, HumanOption, MAX_STATE, Observation, Receipt, Run};
use nuo_plugin_host::app::Package;
use nuo_protocol::tool_output::ToolPayload;
use serde_json::Value;
use std::{collections::HashSet, sync::Arc, time::Duration};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

pub(crate) const MAX_WORKFLOW_TASKS: u32 = 16;
pub(crate) const MAX_WORKFLOW_PAGES: usize = 8;
pub(crate) const MAX_WORKFLOW_TOOLS: u32 = 32;
pub(crate) const MAX_WORKFLOW_HUMAN_PROMPTS: u32 = 4;
pub(crate) const MAX_WORKFLOW_TIMEOUT_SECS: u64 = 600;
const MAX_OBJECTIVE_BYTES: usize = 32_768;
const MAX_SETTINGS_BYTES: usize = 16_384;
const MAX_ANSWER_BYTES: usize = 16_384;

/// One child task or host-side page read requested by a workflow wave.
pub(crate) struct WorkflowTask {
    pub workflow_digest: String,
    pub role: String,
    pub prompt: String,
    pub watch_url: Option<String>,
    pub meter: Option<ScheduledMeter>,
}

/// One deterministic read-only tool invocation requested by an ABI 3+ workflow.
pub(crate) struct WorkflowToolCall {
    pub workflow_digest: String,
    pub role: String,
    pub tool: String,
    pub arguments: Value,
}

/// One structured multiple-choice prompt requested by an ABI 3+ workflow.
#[derive(Debug, Clone)]
pub(crate) struct WorkflowHumanPrompt {
    pub workflow_id: String,
    pub prompt: String,
    pub header: Option<String>,
    pub options: Vec<HumanOption>,
}

/// Outcome of one executed workflow task, tool call, or host-side read.
#[derive(Debug, Clone)]
pub(crate) struct WorkflowTaskOutcome {
    pub ok: bool,
    pub cancelled: bool,
    pub payload: ToolPayload,
}

impl WorkflowTaskOutcome {
    pub(crate) fn succeeded(detail: impl Into<ToolPayload>) -> Self {
        Self {
            ok: true,
            cancelled: false,
            payload: detail.into(),
        }
    }

    pub(crate) fn failed(detail: impl Into<ToolPayload>) -> Self {
        Self {
            ok: false,
            cancelled: false,
            payload: detail.into(),
        }
    }

    pub(crate) fn cancelled(detail: impl Into<ToolPayload>) -> Self {
        Self {
            ok: false,
            cancelled: true,
            payload: detail.into(),
        }
    }
}

/// Host execution seam injected into [`WorkflowRunner`].
///
/// Keeping execution behind this trait preserves the capability boundary:
/// `src/workflows/` never depends on `crate::hosting`, `crate::composition`, or
/// `crate::schedules`.
pub(crate) trait WorkflowExecutor: Send + Sync {
    /// Check the mounted revision against the current host grants.
    fn authorize_revision<'a>(&'a self, digest: &'a str) -> BoxFuture<'a, Result<(), String>>;

    fn execute<'a>(
        &'a self,
        task: WorkflowTask,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, WorkflowTaskOutcome>;

    fn execute_tool<'a>(
        &'a self,
        _call: WorkflowToolCall,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, WorkflowTaskOutcome> {
        Box::pin(async {
            WorkflowTaskOutcome::failed("deterministic tool execution is unavailable in this host")
        })
    }

    fn await_human<'a>(
        &'a self,
        _prompt: WorkflowHumanPrompt,
        _cancel: CancellationToken,
    ) -> BoxFuture<'a, Option<String>> {
        Box::pin(async { None })
    }
}

/// Parameters for one single-cycle interactive or on-demand workflow execution.
#[derive(Debug, Clone)]
pub(crate) struct WorkflowRunRequest {
    pub instance: String,
    pub objective: String,
    pub settings: Value,
    pub state: Value,
    pub max_tasks: u32,
    pub pages: Vec<String>,
    pub timeout: Duration,
}

/// Attested settlement of a completed workflow run.
#[derive(Debug)]
pub(crate) struct WorkflowRunOutput {
    pub workflow_id: String,
    pub digest: String,
    pub success: bool,
    pub report: String,
    pub findings: Vec<Finding>,
    pub structured: Option<nuo_protocol::plugin::report::WorkflowReport>,
    pub tasks_executed: u32,
    pub tools_executed: u32,
    pub requests: u64,
    pub tokens: u64,
    pub finished_at: jiff::Timestamp,
}

/// All execution paths use the same ABI checks as offline verification.
pub(crate) fn validate_action(
    action: &Action,
    roles: &[String],
    event: &Event,
) -> Result<(), &'static str> {
    nuo_app_sdk::validate_action(
        action,
        roles,
        event,
        nuo_protocol::spawn::is_workflow_tool_name,
    )
}

pub(crate) fn map_read_status(status: nuo_agent::spawn::ReadStatus) -> nuo_app_sdk::ReadStatus {
    match status {
        nuo_agent::spawn::ReadStatus::Confirmed => nuo_app_sdk::ReadStatus::Confirmed,
        nuo_agent::spawn::ReadStatus::NotCalled => nuo_app_sdk::ReadStatus::NotCalled,
        nuo_agent::spawn::ReadStatus::Truncated => nuo_app_sdk::ReadStatus::Truncated,
        nuo_agent::spawn::ReadStatus::InvalidArticle => nuo_app_sdk::ReadStatus::InvalidArticle,
        nuo_agent::spawn::ReadStatus::InvalidSequence => nuo_app_sdk::ReadStatus::InvalidSequence,
    }
}

pub(crate) struct WorkflowRunner;

impl WorkflowRunner {
    /// Execute `package` for one bounded cycle until `Action::Commit`, error,
    /// timeout, or cancellation.
    pub(crate) async fn run(
        package: Arc<Package>,
        request: WorkflowRunRequest,
        executor: &dyn WorkflowExecutor,
        cancel: CancellationToken,
    ) -> Result<WorkflowRunOutput, String> {
        if request.objective.trim().is_empty() || request.objective.len() > MAX_OBJECTIVE_BYTES {
            return Err("workflow objective must be non-empty and at most 32768 bytes".into());
        }
        if !(1..=MAX_WORKFLOW_TASKS).contains(&request.max_tasks) {
            return Err(format!(
                "workflow max_tasks must be between 1 and {MAX_WORKFLOW_TASKS}"
            ));
        }
        if request.pages.len() > MAX_WORKFLOW_PAGES {
            return Err(format!(
                "workflow accepts at most {MAX_WORKFLOW_PAGES} authorized pages"
            ));
        }
        if request.timeout.is_zero()
            || request.timeout > Duration::from_secs(MAX_WORKFLOW_TIMEOUT_SECS)
        {
            return Err(format!(
                "workflow timeout must be between 1 and {MAX_WORKFLOW_TIMEOUT_SECS} seconds"
            ));
        }
        if request.settings.to_string().len() > MAX_SETTINGS_BYTES {
            return Err("workflow settings exceed 16384 bytes".into());
        }
        if request.state.to_string().len() > MAX_STATE {
            return Err("workflow initial state exceeds limit".into());
        }

        let started = jiff::Timestamp::now().as_second();
        let mut deadline = Instant::now() + request.timeout;
        let diagnostics = package.manifest.receipt_diagnostics;
        let mut event = Event {
            change: None,
            abi: package.manifest.abi,
            instance: request.instance,
            cycle: 1,
            started,
            now: started,
            interval_secs: None,
            objective: request.objective,
            settings: request.settings,
            state: request.state,
            remaining: request.max_tasks,
            pages: request.pages,
            results: Vec::new(),
        };

        let mut seen_reads = HashSet::new();
        let mut tasks_executed: u32 = 0;
        let mut tools_executed: u32 = 0;
        let mut human_prompts: u32 = 0;
        let mut total_requests: u64 = 0;
        let mut total_tokens: u64 = 0;

        loop {
            if cancel.is_cancelled() {
                return Err("workflow cancelled".into());
            }
            if Instant::now() >= deadline {
                return Err("workflow exceeded timeout".into());
            }
            event.now = jiff::Timestamp::now().as_second();
            let engine = Arc::clone(&package);
            let mut decide_handle = tokio::task::spawn_blocking(move || {
                let action = engine.decide(&event);
                (event, action)
            });
            let (returned_event, action) = tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err("workflow cancelled".into()),
                _ = tokio::time::sleep_until(deadline) => return Err("workflow exceeded timeout".into()),
                res = &mut decide_handle => {
                    let (ev, act) = res.map_err(|e| format!("workflow decision task failed: {e}"))?;
                    (ev, act.map_err(|e| format!("workflow failed to produce a valid action: {e}"))?)
                }
            };
            event = returned_event;

            validate_action(&action, &package.manifest.roles, &event)
                .map_err(|reason| reason.to_string())?;

            // Child work rechecks after acquiring its slot. Prompts and commits
            // have no child slot and must also respect mid-run revocation.
            if matches!(action, Action::Commit { .. } | Action::AwaitHuman { .. }) {
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => return Err("workflow cancelled".into()),
                    _ = tokio::time::sleep_until(deadline) => return Err("workflow exceeded timeout".into()),
                    result = executor.authorize_revision(&package.digest) => result?,
                }
            }

            match action {
                Action::Commit {
                    state: _,
                    report,
                    success,
                    findings,
                    structured_report,
                } => {
                    let structured = match structured_report {
                        Some(sr) => {
                            let valid =
                                attestation::verify_structured_report(sr, success, &event, &[])
                                    .map_err(str::to_string)?;
                            Some(valid)
                        }
                        None => None,
                    };
                    return Ok(WorkflowRunOutput {
                        workflow_id: package.manifest.id.clone(),
                        digest: package.digest.clone(),
                        success,
                        report,
                        findings,
                        structured,
                        tasks_executed,
                        tools_executed,
                        requests: total_requests,
                        tokens: total_tokens,
                        finished_at: jiff::Timestamp::now(),
                    });
                }
                Action::Read { role, url } => {
                    if !seen_reads.insert(url.clone()) {
                        return Err("Undeclared or repeated app read".into());
                    }
                    let task = WorkflowTask {
                        workflow_digest: package.digest.clone(),
                        role: role.clone(),
                        prompt: String::new(),
                        watch_url: Some(url.clone()),
                        meter: None,
                    };
                    let outcome = execute_with_deadline(&cancel, deadline, |token| {
                        executor.execute(task, token)
                    })
                    .await?;
                    if outcome.cancelled {
                        return Err("workflow cancelled".into());
                    }
                    let observation = if outcome.ok
                        && outcome.payload.text.len() == 64
                        && outcome.payload.text.bytes().all(|b| b.is_ascii_hexdigit())
                    {
                        Some(Observation {
                            url,
                            digest: outcome.payload.text,
                            quoted_fields: Vec::new(),
                        })
                    } else {
                        None
                    };
                    let (read_status, observed_at) = if diagnostics {
                        (
                            Some(if observation.is_some() {
                                nuo_app_sdk::ReadStatus::Confirmed
                            } else {
                                nuo_app_sdk::ReadStatus::InvalidArticle
                            }),
                            Some(jiff::Timestamp::now().as_second()),
                        )
                    } else {
                        (None, None)
                    };
                    event.results.push(Receipt {
                        role,
                        answer: None,
                        observation,
                        read_status,
                        observed_at,
                        tool: None,
                        ok: None,
                        human_choice: None,
                        human_form: None,
                        artifact: None,
                    });
                }
                Action::Tool {
                    role,
                    tool,
                    arguments,
                } => {
                    if tools_executed >= MAX_WORKFLOW_TOOLS {
                        return Err("workflow deterministic tool budget exhausted".into());
                    }
                    tools_executed += 1;
                    let call = WorkflowToolCall {
                        workflow_digest: package.digest.clone(),
                        role: role.clone(),
                        tool: tool.clone(),
                        arguments,
                    };
                    let outcome = execute_with_deadline(&cancel, deadline, |token| {
                        executor.execute_tool(call, token)
                    })
                    .await?;
                    if outcome.cancelled {
                        return Err("workflow cancelled".into());
                    }
                    let observed_at = diagnostics.then(|| jiff::Timestamp::now().as_second());
                    event.push_tool_result(
                        role,
                        tool,
                        outcome.ok,
                        outcome.payload.text,
                        outcome.payload.structured,
                        observed_at,
                    );
                }
                Action::AwaitForm { .. } => {
                    // A local owner review and a durable wait are required.
                    // The live-agent choice broker cannot authorize a form.
                    return Err("owner forms require a scheduled workflow".into());
                }
                Action::AwaitHuman {
                    prompt,
                    header,
                    options,
                } => {
                    if human_prompts >= MAX_WORKFLOW_HUMAN_PROMPTS {
                        return Err("workflow human prompt limit exhausted".into());
                    }
                    human_prompts += 1;
                    let wait_started = Instant::now();
                    let human_cancel = cancel.child_token();
                    let _guard = human_cancel.clone().drop_guard();
                    let req = WorkflowHumanPrompt {
                        workflow_id: package.manifest.id.clone(),
                        prompt,
                        header,
                        options,
                    };
                    let chosen = tokio::select! {
                        biased;
                        _ = cancel.cancelled() => {
                            human_cancel.cancel();
                            return Err("workflow cancelled".into());
                        }
                        answer = executor.await_human(req, human_cancel.clone()) => answer,
                    };
                    // Pause the execution deadline while waiting for operator judgment.
                    deadline += wait_started.elapsed().min(request.timeout);
                    let observed_at = diagnostics.then(|| jiff::Timestamp::now().as_second());
                    event.results.push(Receipt {
                        role: "human".into(),
                        answer: chosen.clone(),
                        observation: None,
                        read_status: None,
                        observed_at,
                        tool: None,
                        ok: Some(chosen.is_some()),
                        human_choice: chosen,
                        human_form: None,
                        artifact: None,
                    });
                }
                Action::Run { role, prompt } => {
                    execute_run_wave(
                        &package.digest,
                        &mut event,
                        vec![Run { role, prompt }],
                        executor,
                        &cancel,
                        deadline,
                        diagnostics,
                        &mut tasks_executed,
                        &mut total_requests,
                        &mut total_tokens,
                    )
                    .await?;
                }
                Action::Batch { runs } => {
                    execute_run_wave(
                        &package.digest,
                        &mut event,
                        runs,
                        executor,
                        &cancel,
                        deadline,
                        diagnostics,
                        &mut tasks_executed,
                        &mut total_requests,
                        &mut total_tokens,
                    )
                    .await?;
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn execute_run_wave(
    workflow_digest: &str,
    event: &mut Event,
    runs: Vec<Run>,
    executor: &dyn WorkflowExecutor,
    cancel: &CancellationToken,
    deadline: Instant,
    diagnostics: bool,
    tasks_executed: &mut u32,
    total_requests: &mut u64,
    total_tokens: &mut u64,
) -> Result<(), String> {
    let count = u32::try_from(runs.len()).map_err(|_| "workflow task count overflow")?;
    event.remaining = event
        .remaining
        .checked_sub(count)
        .ok_or_else(|| "workflow task budget exhausted".to_string())?;
    *tasks_executed = tasks_executed.saturating_add(count);

    let wave_cancel = cancel.child_token();
    let _drop_guard = wave_cancel.clone().drop_guard();

    let futures = runs.into_iter().map(|run| {
        let meter = ScheduledMeter::new(None);
        meter.observe_single_read();
        let role = run.role.clone();
        let task = WorkflowTask {
            workflow_digest: workflow_digest.to_owned(),
            role: run.role,
            prompt: run.prompt,
            watch_url: None,
            meter: Some(meter.clone()),
        };
        let task_cancel = wave_cancel.clone();
        async move {
            let outcome = executor.execute(task, task_cancel).await;
            (role, meter, outcome)
        }
    });

    let wave = join_all(futures);
    let results = tokio::select! {
        biased;
        _ = cancel.cancelled() => {
            wave_cancel.cancel();
            return Err("workflow cancelled".into());
        }
        _ = tokio::time::sleep_until(deadline) => {
            wave_cancel.cancel();
            return Err("workflow exceeded timeout".into());
        }
        done = wave => done,
    };

    for (role, meter, outcome) in results {
        let usage = meter.snapshot();
        *total_requests = total_requests.saturating_add(usage.requests);
        *total_tokens = total_tokens.saturating_add(usage.tokens);
        if outcome.cancelled {
            return Err("workflow cancelled".into());
        }
        let observation = if outcome.ok {
            meter.observed_article().map(|(url, digest)| Observation {
                url,
                digest,
                quoted_fields: meter.quoted_fields(),
            })
        } else {
            None
        };
        let answer = (outcome.ok && outcome.payload.text.len() <= MAX_ANSWER_BYTES)
            .then_some(outcome.payload.text);
        let (read_status, observed_at) = if diagnostics {
            let status = meter.read_status().map(map_read_status);
            let observed = meter
                .observed_at()
                .or_else(|| Some(jiff::Timestamp::now().as_second()));
            (status, observed)
        } else {
            (None, None)
        };
        event.results.push(Receipt {
            role,
            answer,
            observation,
            read_status,
            observed_at,
            tool: None,
            ok: None,
            human_choice: None,
            human_form: None,
            artifact: None,
        });
    }
    Ok(())
}

async fn execute_with_deadline<F: Future<Output = WorkflowTaskOutcome>>(
    cancel: &CancellationToken,
    deadline: Instant,
    execute: impl FnOnce(CancellationToken) -> F,
) -> Result<WorkflowTaskOutcome, String> {
    let task_cancel = cancel.child_token();
    let _drop_guard = task_cancel.clone().drop_guard();
    tokio::select! {
        biased;
        _ = cancel.cancelled() => {
            task_cancel.cancel();
            Err("workflow cancelled".into())
        }
        _ = tokio::time::sleep_until(deadline) => {
            task_cancel.cancel();
            Err("workflow exceeded timeout".into())
        }
        outcome = execute(task_cancel.clone()) => Ok(outcome),
    }
}
