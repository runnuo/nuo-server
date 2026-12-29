//! Run a scheduled, non-interactive child in one existing durable thread.
//! The daemon owns schedules. A hosted session lends the same execution
//! runtime, parent permission checks and admission gates as foreground work.

use super::*;
use crate::schedules::{ControlHost, Dispatch, LiveSession, authorized};
use futures::future::BoxFuture;
use nuo_agent::spawn::SpawnRequest;
use nuo_protocol::plugin::readiness::ParentCheck;
use std::time::Duration;

mod routing;

impl ControlHost for ThreadRegistry {
    fn database(&self) -> Result<nuo_persistence::db::PersistenceHandle, String> {
        Ok(self.storage.database()?.clone())
    }

    fn schedule_config(&self) -> crate::SharedConfig {
        self.shared_config.clone()
    }

    fn live_session<'a>(
        &'a self,
        session: &'a str,
    ) -> BoxFuture<'a, Option<Result<LiveSession, ParentCheck>>> {
        Box::pin(async move {
            let entry = self.get(session).await?;
            Some(match &entry.spawn {
                None => Err(ParentCheck::NoSpawn),
                Some(lock) => lock
                    .try_read()
                    .map(|s| LiveSession {
                        runtime: s.runtime.clone(),
                        digests: s.digests(),
                    })
                    .map_err(|_| ParentCheck::Unavailable),
            })
        })
    }

    fn sync_spawn_grants(&self, grants: Option<Vec<String>>) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            self.sync_live_spawn_grants(grants).await;
        })
    }
}

impl ThreadRegistry {
    /// A reload can occur during assembly. Reconcile before the mailbox or
    /// driver can run work and publish the gate under the same config read.
    pub(super) async fn register_spawn(
        &self,
        pending: &PendingSession,
        mut spawn: crate::composition::role_plugins::SessionSpawn,
        initial: &nuo_persistence::config::CollaborationConfig,
        db: &nuo_persistence::db::PersistenceHandle,
    ) -> Result<Arc<SpawnGate>, String> {
        let config = self.shared_config.read().await;
        let current = &config.collaboration;
        if current.spawn != initial.spawn || current.delegated_tools != initial.delegated_tools {
            let grants = current.spawn.clone();
            let tools = current.delegated_tools.clone();
            let db = db.clone();
            spawn = tokio::task::spawn_blocking(move || {
                spawn.sync_grants(grants.as_deref(), &tools, &db);
                spawn
            })
            .await
            .map_err(|error| format!("could not synchronize session grants: {error}"))?;
        }
        let gate = Arc::new(SpawnGate::new(spawn));
        pending
            .spawn
            .set(Arc::downgrade(&gate))
            .map_err(|_| "session runtime already registered")?;
        Ok(gate)
    }

    /// Incrementally refresh the spawn catalog of every hosted session after
    /// spawn or delegated tool grants change, without blocking on in-flight children
    /// or silently re-hashing unchanged roles.
    pub(crate) async fn sync_live_spawn_grants(&self, grants: Option<Vec<String>>) {
        let Ok(db) = self.storage.database().cloned() else {
            return;
        };
        // Lock in promotion order so each runtime is seen exactly once.
        let gates: Vec<_> = {
            let building = self.building.lock().await;
            let hosted = self.sessions.lock().await;
            building
                .values()
                .filter_map(|p| p.spawn.get()?.upgrade())
                .chain(hosted.values().filter_map(|s| s.spawn.clone()))
                .collect()
        };
        let mut spawns = Vec::new();
        for gate in gates {
            spawns.push(gate.read().await.clone());
        }
        if spawns.is_empty() {
            return;
        }
        // Read the two grants together. A stale refresh must never restore a
        // tool after a newer owner operation revoked it.
        let config = self.shared_config.clone().read_owned().await;
        if config.collaboration.spawn != grants {
            return;
        }
        let _ = tokio::task::spawn_blocking(move || {
            for spawn in spawns {
                spawn.sync_grants(
                    grants.as_deref(),
                    &config.collaboration.delegated_tools,
                    &db,
                );
            }
        })
        .await;
    }

    /// Incrementally refresh the `"workflows"` host tool (`run_workflow`) on
    /// every hosted root session after `[collaboration].workflows` changes.
    pub(crate) async fn sync_live_workflow_grants(&self, workflows: Vec<String>) {
        struct SyncTarget {
            session_id: String,
            agent: Arc<Agent>,
            events: broadcast::Sender<AgentResponse>,
            spawn: crate::composition::role_plugins::SessionSpawn,
            persistence: nuo_persistence::db::PersistenceHandle,
            cancel: CancellationToken,
        }
        let targets: Vec<SyncTarget> = {
            let guard = self.sessions.lock().await;
            guard
                .iter()
                .filter_map(|(id, entry)| {
                    let agent = entry.agent_for_session_end.as_ref()?.clone();
                    let spawn = entry.spawn.as_ref()?.try_read().ok()?.clone();
                    Some(SyncTarget {
                        session_id: id.clone(),
                        agent,
                        events: entry.events.clone(),
                        spawn,
                        persistence: entry.session.persistence().clone(),
                        cancel: entry.cancel.clone(),
                    })
                })
                .collect()
        };
        if targets.is_empty() {
            return;
        }
        let (workflows, authorized) = tokio::task::spawn_blocking(move || {
            let authorized = crate::workflows::resolve_workflow_grants(&workflows);
            (workflows, authorized)
        })
        .await
        .unwrap_or_default();
        // A slower inventory scan must not publish a superseded grant list.
        let config = self.shared_config.read().await;
        if config.collaboration.workflows != workflows {
            return;
        }
        for target in targets {
            let events = target.events;
            let emit = Arc::new(move |event| {
                let _ = events.send(nuo_agent::orchestration::round_response(
                    &target.session_id,
                    event,
                ));
            });
            crate::composition::workflow_tool::sync_session_workflow_tool(
                &target.agent,
                &self.shared_config,
                emit,
                &target.spawn,
                target.persistence,
                &target.cancel,
                &authorized,
            );
        }
    }

    pub(crate) async fn run_scheduled(
        self: &Arc<Self>,
        dispatch: Dispatch,
        cancel: &CancellationToken,
    ) -> Result<nuo_protocol::tool_output::ToolPayload, String> {
        let Dispatch {
            plan,
            role,
            prompt,
            meter,
            evidence,
            watch_url,
            tool_call,
        } = dispatch;
        let session_id = plan.session.as_str();
        let request = SpawnRequest {
            description: format!("Schedule {}", plan.id),
            prompt,
            role,
            background: false,
        };
        let entry = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err("scheduled work cancelled".into()),
            result = self.scheduled_session(session_id) => result?,
        };
        let spawn = entry.spawn.as_ref().ok_or("session has no spawn runtime")?;
        // Keep the session out of idle suspension only for the duration of the
        // run. A broadcast subscription never adds an interactive human.
        let mut events = entry.events.subscribe();
        let spawn = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err("scheduled work cancelled".into()),
            _ = entry.cancel.cancelled() => return Err("session closed".into()),
            guard = spawn.read() => guard,
        };

        let execution = entry.cancel.child_token();
        let _cancel_on_drop = execution.clone().drop_guard();
        // Check host grants only once the runtime has a child slot. They can
        // change while foreground work occupies the session's full budget.
        let authorize = async |role: &str| {
            spawn.revalidate(role, entry.session.persistence()).await?;
            self.ensure_live(session_id, &entry).await?;
            if let Some(app) = &plan.app
                && !nuo_plugin_host::app::present(&app.sha256).await
            {
                return Err("Application no longer installed".into());
            }
            if !authorized(&*self.shared_config.read().await, &plan, role) {
                return Err(format!("schedule no longer permits role '{role}'"));
            }
            // A change notification or shared seed rechecks both plans after its
            // database read. Keep this the final await before child startup.
            if let Some(guard) = &evidence
                && !guard
                    .current(&self.shared_config, self.storage.database()?, &plan)
                    .await
            {
                return Err("scheduled evidence is no longer authorized or current".into());
            }
            Ok(())
        };
        let child = async {
            if let Some(url) = watch_url {
                if !plan
                    .app
                    .as_ref()
                    .is_some_and(|app| app.pages.contains(&url))
                    && !plan
                        .team
                        .as_ref()
                        .and_then(|t| t.watch.as_ref().map(|w| (t, w)))
                        .is_some_and(|(team, watch)| {
                            watch.sources.iter().any(|source| {
                                source.url == url
                                    && team.scouts.iter().any(|scout| {
                                        scout.domain == source.domain && scout.role == request.role
                                    })
                            })
                        })
                {
                    return Err("unregistered patrol source".into());
                }
                return spawn
                    .runtime
                    .run_scheduled_read(request, &execution, authorize, &url)
                    .await
                    .map(Into::into);
            }
            if let Some((tool_name, arguments)) = tool_call {
                return spawn
                    .runtime
                    .run_scheduled_tool(request, &execution, authorize, &tool_name, &arguments)
                    .await;
            }
            if let Some(policy) = plan.app.as_ref().and_then(|app| app.routing.as_ref()) {
                let meter = meter.ok_or("routed inference requires a task budget")?;
                // One reserved task, one meter. Only a local refusal or an
                // explicitly unbilled rate limit can advance this iterator.
                for route in policy.candidates(&request.role) {
                    let admit = async |role: &str| {
                        let candidate = self.workflow_inference(policy, route).await?;
                        // Resolution reads local stores and may have queued on
                        // the blocking pool. Check live grants afterwards.
                        authorize(role).await?;
                        Ok(candidate)
                    };
                    let prior = meter.snapshot();
                    let result = spawn
                        .runtime
                        .run_scheduled_inference(request.clone(), &execution, admit, meter.clone())
                        .await;
                    tracing::info!(
                        schedule = %plan.id,
                        role = %request.role,
                        connection = %route.connection,
                        provider = %route.provider,
                        model = %route.model,
                        dispatched = meter.snapshot().requests > prior.requests,
                        outcome = match &result {
                            Ok(Some(_)) => "completed",
                            Ok(None) => "declined",
                            Err(_) => "stopped",
                        },
                        "scheduled inference route"
                    );
                    if let Some(answer) = result? {
                        return Ok(answer.into());
                    }
                }
                return Err("no permitted workflow model route available within budget".into());
            }
            match meter {
                Some(meter) => {
                    spawn
                        .runtime
                        .run_scheduled_metered(request, &execution, authorize, meter)
                        .await
                }
                None => {
                    spawn
                        .runtime
                        .run_scheduled(request, &execution, authorize)
                        .await
                }
            }
            .map(Into::into)
        };
        tokio::pin!(child);
        let reason = tokio::select! {
            biased;
            _ = cancel.cancelled() => "scheduled work cancelled",
            _ = execution.cancelled() => "session closed",
            _ = thread_changed(&mut events, session_id) => "session identity changed",
            result = &mut child => {
                self.ensure_live(session_id, &entry).await?;
                return result;
            }
        };
        execution.cancel();
        // Permit the child to flush its interrupted transcript, with a hard
        // ceiling below the registry's shutdown barrier for a stuck provider.
        let _ = tokio::time::timeout(Duration::from_secs(2), &mut child).await;
        Err(reason.into())
    }

    async fn scheduled_session(&self, id: &str) -> Result<Arc<HostedThread>, String> {
        if !self.server_phase().admits_work() {
            return Err("server is not accepting scheduled work".into());
        }
        if id.trim().is_empty() {
            return Err("scheduled work requires a durable session id".into());
        }
        let row =
            nuo_persistence::thread::catalog::for_resume(self.storage.database()?, id.to_owned())
                .await?
                .ok_or_else(|| format!("no durable session '{id}'"))?;
        if row.origin != "trunk" {
            return Err("scheduled work requires a user thread".into());
        }
        let target = ThreadTarget::Attach {
            id: Some(id.to_owned()),
        };
        match self.resolve(target, None).await {
            ResolveOutcome::Welcome(handle) => handle.wait_until_ready().await,
            ResolveOutcome::Refused { message, .. } => Err(message),
            ResolveOutcome::Pick { .. } => Err("scheduled work cannot use a thread picker".into()),
        }
    }

    async fn ensure_live(&self, id: &str, entry: &Arc<HostedThread>) -> Result<(), String> {
        if entry.cancel.is_cancelled()
            || entry.session.id().await != id
            || !self
                .get(id)
                .await
                .is_some_and(|current| Arc::ptr_eq(&current, entry))
        {
            return Err("scheduled session changed or closed".into());
        }
        Ok(())
    }
}

/// A session can be repointed in place by a client. Losing the event stream
/// also loses continuity, so a lagged receiver stops its child conservatively.
async fn thread_changed(events: &mut broadcast::Receiver<AgentResponse>, expected: &str) {
    while let Ok(event) = events.recv().await {
        match event {
            AgentResponse::ConversationCleared { thread_id, .. }
            | AgentResponse::ConversationReplaced { thread_id, .. }
                if thread_id != expected =>
            {
                break;
            }
            AgentResponse::Exit => break,
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn internal_thread_is_refused_before_lazy_resume() {
        let temp = tempfile::tempdir().unwrap();
        let db = nuo_persistence::db::PersistenceHandle::spawn(temp.path().join("test.db"), None);
        let id = uuid::Uuid::new_v4().to_string();
        db.upsert_session(nuo_persistence::db::ThreadRecord {
            id: id.clone(),
            parent_id: None,
            origin: "subagent".into(),
            title: None,
            created_at_s: 1,
            updated_at_s: 1,
            workspace_root: None,
            persona: None,
            msg_count: 0,
            last_user_prompt: None,
            digest: None,
            round_counter: 0,
        })
        .await
        .unwrap();
        let registry = ThreadRegistry::prehost_only(db);
        assert!(
            matches!(registry.scheduled_session(&id).await, Err(error) if error.contains("user thread"))
        );
    }

    #[tokio::test]
    async fn unknown_and_cancelled_work_cannot_create_an_unrelated_session() {
        let temp = tempfile::tempdir().unwrap();
        let db = nuo_persistence::db::PersistenceHandle::spawn(temp.path().join("test.db"), None);
        let registry = Arc::new(ThreadRegistry::prehost_only(db));
        let plan = serde_json::from_value(serde_json::json!({
            "id": "check", "session": "unknown", "role":"explore",
            "prompt":"summarize", "every_secs":60,
        }))
        .unwrap();
        let cancel = CancellationToken::new();
        let error = registry
            .run_scheduled(Dispatch::new(&plan), &cancel)
            .await
            .unwrap_err();
        assert!(error.contains("no durable session"));
        cancel.cancel();
        let error = registry
            .run_scheduled(Dispatch::new(&plan), &cancel)
            .await
            .unwrap_err();
        assert!(error.contains("cancelled"));
        assert!(registry.sessions.lock().await.is_empty());
        assert!(registry.building.lock().await.is_empty());
    }
}
