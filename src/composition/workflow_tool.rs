//! Composition bridge mounting [`RunWorkflowTool`] (`run_workflow`) on root
//! hosted sessions using the session's live [`SessionSpawn`] runtime and live
//! [`Agent`] human-request broker (for ABI 3 `Action::AwaitHuman`).
//!
//! Subagents receive only the static [`nuo_tool_sdk::ToolSet`] and never inherit
//! `Origin::Host` dynamic tools, making recursive workflow invocation
//! structurally impossible.

use crate::{
    composition::role_plugins::SessionSpawn,
    workflows::{
        AuthorizedWorkflow, RoleRevalidator, RunWorkflowTool, WorkflowExecutor,
        WorkflowHumanPrompt, WorkflowTask, WorkflowTaskOutcome, WorkflowToolCall,
    },
};
use futures::future::BoxFuture;
use nuo_agent::{Agent, spawn::SpawnRequest};
use nuo_persistence::db::PersistenceHandle;
use nuo_protocol::{RoundEvent, UserQuestion, UserQuestionOption, UserQuestionRequest};
use std::{
    sync::{Arc, Weak},
    time::Duration,
};
use tokio_util::sync::CancellationToken;

type ResponseEmitter = Arc<dyn Fn(RoundEvent) + Send + Sync>;

/// A mounted tool can outlive its grant. Exact pins need only the requested
/// package. For a name, verify the digest and uniqueness in one fresh inventory.
/// Read the current grants after disk I/O so a concurrent withdrawal wins.
async fn authorize_revision(config: &crate::SharedConfig, digest: &str) -> Result<(), String> {
    let pinned = |grants: &[String]| grants.iter().any(|g| g.trim() == digest);
    let exact = pinned(&config.read().await.collaboration.workflows);
    if exact {
        if !nuo_plugin_host::app::present(digest).await {
            return Err("workflow revision is no longer installed".into());
        }
        if pinned(&config.read().await.collaboration.workflows) {
            return Ok(());
        }
    }
    let revisions = tokio::task::spawn_blocking(nuo_plugin_host::app::inventory)
        .await
        .map_err(|err| format!("cannot verify workflow revisions: {err}"))??;
    let revision = revisions
        .iter()
        .find(|r| r.digest == digest)
        .ok_or("workflow revision is no longer installed")?;
    let id = &revision.manifest.id;
    let config = config.read().await;
    let grants = &config.collaboration.workflows;
    if pinned(grants)
        || (nuo_persistence::config::Schedule::valid_topic(id)
            && grants.iter().any(|g| g.trim() == id)
            && !revisions
                .iter()
                .any(|r| r.manifest.id == *id && r.digest != digest))
    {
        return Ok(());
    }
    Err("workflow revision is no longer authorized".into())
}

struct SessionWorkflowExecutor {
    agent: Weak<Agent>,
    config: crate::SharedConfig,
    emit: ResponseEmitter,
    spawn: SessionSpawn,
    persistence: PersistenceHandle,
    session_cancel: CancellationToken,
}

impl SessionWorkflowExecutor {
    // Both kinds of child work pass here after the shared admission wait.
    async fn authorize_child(&self, role: &str, digest: &str) -> Result<(), String> {
        self.spawn.revalidate(role, &self.persistence).await?;
        self.authorize_revision(digest).await
    }
}

impl WorkflowExecutor for SessionWorkflowExecutor {
    fn authorize_revision<'a>(&'a self, digest: &'a str) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(authorize_revision(&self.config, digest))
    }

    fn execute<'a>(
        &'a self,
        task: WorkflowTask,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, WorkflowTaskOutcome> {
        Box::pin(async move {
            if cancel.is_cancelled() || self.session_cancel.is_cancelled() {
                return WorkflowTaskOutcome::cancelled("workflow cancelled");
            }
            let execution = self.session_cancel.child_token();
            let _drop_guard = execution.clone().drop_guard();
            let authorize =
                async |role: &str| self.authorize_child(role, &task.workflow_digest).await;

            let request = SpawnRequest {
                description: format!(
                    "Workflow {}",
                    &task.workflow_digest[..12.min(task.workflow_digest.len())]
                ),
                prompt: task.prompt,
                role: task.role,
                background: false,
            };

            let child = async {
                if let Some(url) = task.watch_url.as_deref() {
                    self.spawn
                        .runtime
                        .run_scheduled_read(request, &execution, authorize, url)
                        .await
                } else if let Some(meter) = task.meter {
                    self.spawn
                        .runtime
                        .run_scheduled_metered(request, &execution, authorize, meter)
                        .await
                } else {
                    self.spawn
                        .runtime
                        .run_scheduled(request, &execution, authorize)
                        .await
                }
            };
            tokio::pin!(child);

            tokio::select! {
                biased;
                _ = cancel.cancelled() => {
                    execution.cancel();
                    let _ = tokio::time::timeout(Duration::from_secs(2), &mut child).await;
                    WorkflowTaskOutcome::cancelled("workflow cancelled")
                }
                _ = self.session_cancel.cancelled() => {
                    execution.cancel();
                    let _ = tokio::time::timeout(Duration::from_secs(2), &mut child).await;
                    WorkflowTaskOutcome::cancelled("session closed")
                }
                result = &mut child => match result {
                    Ok(answer) => WorkflowTaskOutcome::succeeded(answer),
                    Err(error) => {
                        if cancel.is_cancelled() || self.session_cancel.is_cancelled() {
                            WorkflowTaskOutcome::cancelled(error)
                        } else {
                            WorkflowTaskOutcome::failed(error)
                        }
                    }
                },
            }
        })
    }

    fn execute_tool<'a>(
        &'a self,
        call: WorkflowToolCall,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, WorkflowTaskOutcome> {
        Box::pin(async move {
            if cancel.is_cancelled() || self.session_cancel.is_cancelled() {
                return WorkflowTaskOutcome::cancelled("workflow cancelled");
            }
            let execution = self.session_cancel.child_token();
            let _drop_guard = execution.clone().drop_guard();
            let authorize =
                async |role: &str| self.authorize_child(role, &call.workflow_digest).await;

            let request = SpawnRequest {
                description: "Workflow tool".into(),
                prompt: format!("Deterministic tool invocation: {}", call.tool),
                role: call.role,
                background: false,
            };

            let tool_fut = self.spawn.runtime.run_scheduled_tool(
                request,
                &execution,
                authorize,
                &call.tool,
                &call.arguments,
            );
            tokio::pin!(tool_fut);

            tokio::select! {
                biased;
                _ = cancel.cancelled() => {
                    execution.cancel();
                    let _ = tokio::time::timeout(Duration::from_secs(2), &mut tool_fut).await;
                    WorkflowTaskOutcome::cancelled("workflow cancelled")
                }
                _ = self.session_cancel.cancelled() => {
                    execution.cancel();
                    let _ = tokio::time::timeout(Duration::from_secs(2), &mut tool_fut).await;
                    WorkflowTaskOutcome::cancelled("session closed")
                }
                result = &mut tool_fut => match result {
                    Ok(payload) => WorkflowTaskOutcome::succeeded(payload),
                    Err(error) => {
                        if cancel.is_cancelled() || self.session_cancel.is_cancelled() {
                            WorkflowTaskOutcome::cancelled(error)
                        } else {
                            WorkflowTaskOutcome::failed(error)
                        }
                    }
                },
            }
        })
    }

    fn await_human<'a>(
        &'a self,
        prompt: WorkflowHumanPrompt,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, Option<String>> {
        Box::pin(async move {
            let agent = self.agent.upgrade()?;
            let request = UserQuestionRequest {
                id: format!("workflow_human_{}", uuid::Uuid::new_v4()),
                questions: vec![UserQuestion {
                    header: prompt.header,
                    question: prompt.prompt,
                    options: prompt
                        .options
                        .into_iter()
                        .map(|o| UserQuestionOption {
                            label: o.label,
                            description: o.description,
                        })
                        .collect(),
                    multi_select: false,
                }],
                origin: Some(format!("workflow:{}", prompt.workflow_id)),
            };
            let emit = Arc::clone(&self.emit);
            let combined = self.session_cancel.child_token();
            let _drop_guard = combined.clone().drop_guard();
            let ask = agent.prompt_human_question(request, &combined, move |req| {
                emit(RoundEvent::UserQuestionRequest(req));
            });
            tokio::pin!(ask);
            let answers = tokio::select! {
                biased;
                _ = cancel.cancelled() => {
                    combined.cancel();
                    return None;
                }
                _ = self.session_cancel.cancelled() => {
                    combined.cancel();
                    return None;
                }
                result = &mut ask => result,
            };
            answers
                .into_iter()
                .flatten()
                .next()
                .and_then(|labels| labels.into_iter().next())
        })
    }
}

/// Mount, replace, or unmount the `"workflows"` host tool namespace on a live
/// root session `agent` based on the resolved `[collaboration].workflows` list.
pub(crate) fn sync_session_workflow_tool(
    agent: &Arc<Agent>,
    config: &crate::SharedConfig,
    emit: ResponseEmitter,
    spawn: &SessionSpawn,
    persistence: PersistenceHandle,
    session_cancel: &CancellationToken,
    authorized: &[AuthorizedWorkflow],
) {
    if authorized.is_empty() {
        agent.replace_host_tools("workflows", Vec::new());
        return;
    }
    let executor: Arc<dyn WorkflowExecutor> = Arc::new(SessionWorkflowExecutor {
        agent: Arc::downgrade(agent),
        config: config.clone(),
        emit,
        spawn: spawn.clone(),
        persistence: persistence.clone(),
        session_cancel: session_cancel.clone(),
    });
    let rev_spawn = spawn.clone();
    let rev_db = persistence;
    let revalidator: RoleRevalidator = Arc::new(move |role| {
        let spawn = rev_spawn.clone();
        let db = rev_db.clone();
        Box::pin(async move { spawn.revalidate(&role, &db).await })
    });
    let tool = Arc::new(RunWorkflowTool::new(
        authorized.to_vec(),
        executor,
        revalidator,
    ));
    agent.replace_host_tools("workflows", vec![tool]);
}
