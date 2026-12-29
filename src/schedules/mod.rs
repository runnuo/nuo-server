//! Daemon-owned timed work. The injected executor alone knows how to wake
//! a session. Scheduler workers never construct a provider or grant a tool.
mod alerts;
mod app;
pub(crate) use alerts::{ScheduleAlert, latest_alert, tracked};
mod events;
mod goals;
mod history;
mod ledger;
mod management;
pub(crate) use history::query as query_history;
pub(crate) use ledger::Reason as CompletionReason;
pub(crate) use management::manage;
mod extensions;
mod readiness;
mod revision;
mod setup;
pub use revision::switch_revision;
pub(crate) use setup::setup;
mod signals;
mod team;
mod tracking;
mod view;
pub(crate) use extensions::{extensions, invoke};
pub use view::{acknowledge, agenda, emit, feedback, inbox, inspect, review, snapshot, strategy};

use futures::{FutureExt, StreamExt, future::BoxFuture, stream::FuturesUnordered};
use jiff::Timestamp;
use ledger::{Cursor, Outcome};
use nuo_persistence::{
    config::{Config, Schedule},
    db::PersistenceHandle,
};
use nuo_protocol::tool_output::ToolPayload;
use std::{
    collections::{BTreeMap, HashMap},
    panic::AssertUnwindSafe,
    sync::Arc,
    time::Duration,
};
use tokio::sync::{Semaphore, broadcast, mpsc};
use tokio_util::sync::CancellationToken;

const CONCURRENCY: usize = 4;
pub(crate) type Executor = Arc<
    dyn Fn(Dispatch, CancellationToken) -> BoxFuture<'static, Result<ToolPayload, String>>
        + Send
        + Sync,
>;

/// Snapshot of one live parent session for read-only workflow diagnostics.
pub(crate) struct LiveSession {
    pub runtime: Arc<nuo_agent::SpawnRuntime>,
    pub digests: BTreeMap<String, String>,
}

/// Host capabilities injected into owner workflow control operations so the
/// schedules capability stays independent of `crate::hosting`.
pub(crate) trait ControlHost: Send + Sync {
    fn database(&self) -> Result<PersistenceHandle, String>;
    fn schedule_config(&self) -> crate::SharedConfig;
    fn live_session<'a>(
        &'a self,
        session: &'a str,
    ) -> BoxFuture<'a, Option<Result<LiveSession, nuo_protocol::plugin::readiness::ParentCheck>>>;
    fn sync_spawn_grants(&self, grants: Option<Vec<String>>) -> BoxFuture<'_, ()>;
}

/// Keep the immutable owner plan separate from the per-attempt role and
/// prompt. The host can recheck the exact plan after waiting for admission.
pub(crate) struct Dispatch {
    pub plan: Schedule,
    pub role: String,
    pub prompt: String,
    pub meter: Option<nuo_agent::spawn::ScheduledMeter>,
    pub evidence: Option<Box<EvidenceGuard>>,
    /// A host-declared page check uses the same admission path but no inference.
    pub watch_url: Option<String>,
    /// An ABI 3 deterministic read-only tool call uses the same admission path
    /// without inference.
    pub tool_call: Option<(String, serde_json::Value)>,
}

/// A transient check on evidence already selected for this claim. A queued
/// child may start only while that exact evidence remains eligible.
#[derive(Clone)]
pub(crate) enum EvidenceGuard {
    Exploration(team::ExplorationSeed, Option<Timestamp>),
    Change(events::ChangeGuard),
}

impl EvidenceGuard {
    pub(crate) async fn current(
        &self,
        config: &crate::SharedConfig,
        db: &PersistenceHandle,
        target: &Schedule,
    ) -> bool {
        match self {
            Self::Exploration(seed, anchor) => seed.current(config, db, target, *anchor).await,
            Self::Change(change) => change.current(config, db, target).await,
        }
    }
}

impl Dispatch {
    pub(crate) fn new(plan: &Schedule) -> Self {
        Self {
            plan: plan.clone(),
            role: plan.role.clone(),
            prompt: plan.prompt.clone(),
            meter: None,
            evidence: None,
            watch_url: None,
            tool_call: None,
        }
    }
}

fn required_roles(plan: &Schedule) -> impl Iterator<Item = &str> {
    let scouts = plan
        .team
        .iter()
        .flat_map(|team| team.scouts.iter().map(|s| s.role.as_str()));
    let delegates = plan
        .goal
        .iter()
        .flat_map(|goal| goal.delegates.iter().map(String::as_str));
    std::iter::once(plan.role.as_str())
        .chain(scouts)
        .chain(delegates)
        .chain(
            plan.app
                .iter()
                .flat_map(|app| app.delegates.iter().map(String::as_str)),
        )
}

/// Owner schedule edits publish roles and delegated package grants together.
/// The independent interactive workflow grant reload stays with the daemon.
fn apply_schedule_grants(live: &mut Config, candidate: Config) -> Option<Option<Vec<String>>> {
    let next = candidate.collaboration;
    let changed = live.collaboration.spawn != next.spawn
        || live.collaboration.delegated_tools != next.delegated_tools;
    live.schedules = candidate.schedules;
    live.collaboration.spawn = next.spawn;
    live.collaboration.delegated_tools = next.delegated_tools;
    changed.then(|| live.collaboration.spawn.clone())
}

pub(crate) fn authorized(config: &Config, plan: &Schedule, role: &str) -> bool {
    required_roles(plan).any(|r| r == role)
        && config.schedules.contains(plan)
        && granted(config, plan)
}

fn role_granted(roles: Option<&[String]>, role: &str) -> bool {
    if matches!(role, "debug" | "title") {
        return false;
    }
    match roles {
        None => matches!(role, "explore" | "skill"),
        Some(roles) => roles.iter().any(|id| id == role),
    }
}

// A paused or revoked source also stops its followers, including deeper
// chains. Bound the walk even for hand-constructed in-memory configurations.
fn granted(config: &Config, plan: &Schedule) -> bool {
    let roles = config.collaboration.spawn.as_deref();
    let mut current = plan;
    for _ in 0..=config.schedules.len() {
        if !current.enabled || !required_roles(current).all(|r| role_granted(roles, r)) {
            return false;
        }
        let Some(id) = &current.on_change else {
            return true;
        };
        let Some(source) = config
            .schedules
            .iter()
            .find(|p| p.id == *id && p.session == plan.session && p.tracking.is_some())
        else {
            return false;
        };
        current = source;
    }
    false
}

/// Lifetime is the daemon instance lock. No independent per-thread wake loops.
/// A replaced plan waits for the previous worker to settle before it can start.
pub(crate) async fn serve(
    db: PersistenceHandle,
    config: crate::SharedConfig,
    execute: Executor,
    notices: mpsc::Sender<(String, ScheduleAlert)>,
    shutdown: CancellationToken,
) {
    while let Err(error) = ledger::recover_with_config(&db, &config).await {
        tracing::error!(%error, "schedule recovery failed, delaying activation");
        tokio::select! {
            _ = shutdown.cancelled() => return,
            _ = tokio::time::sleep(Duration::from_secs(10)) => {}
        }
    }
    let slots = Arc::new(Semaphore::new(CONCURRENCY));
    let changes = broadcast::Sender::new(64);
    let mut workers = FuturesUnordered::new();
    let mut live: HashMap<String, (Schedule, CancellationToken)> = HashMap::new();
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            biased;
            _ = shutdown.cancelled() => break,
            Some(id) = workers.next(), if !workers.is_empty() => {
                live.remove(&id);
                continue;
            }
            _ = tick.tick() => {}
        }
        let cfg = config.read().await;
        let desired: BTreeMap<_, _> = cfg
            .schedules
            .iter()
            .filter(|plan| granted(&cfg, plan))
            .map(|plan| (plan.id.as_str(), plan))
            .collect();
        for (plan, stop) in live.values() {
            if desired.get(plan.id.as_str()).copied() != Some(plan) {
                stop.cancel();
            }
        }
        for plan in desired.into_values() {
            if live.contains_key(&plan.id) {
                continue;
            }
            let stop = shutdown.child_token();
            live.insert(plan.id.clone(), (plan.clone(), stop.clone()));
            let worker = Worker {
                db: db.clone(),
                plan: plan.clone(),
                execute: execute.clone(),
                changes: changes.clone(),
                notices: notices.clone(),
                slots: slots.clone(),
                stop,
                config: config.clone(),
            };
            workers.push(worker.run().boxed());
        }
    }
    // Shutdown already cancelled every child token. Keep polling until
    // terminal writes complete or the host's overall drain deadline expires.
    while workers.next().await.is_some() {}
}

struct Worker {
    db: PersistenceHandle,
    plan: Schedule,
    execute: Executor,
    slots: Arc<Semaphore>,
    changes: broadcast::Sender<String>,
    notices: mpsc::Sender<(String, ScheduleAlert)>,
    stop: CancellationToken,
    config: crate::SharedConfig,
}

impl Worker {
    async fn run(self) -> String {
        let mut backoff = 1;
        while !self.stop.is_cancelled() {
            match self.drive().await {
                Ok(()) => break,
                Err(error) => {
                    tracing::error!(schedule = %self.plan.id, %error, "schedule unavailable");
                    tokio::select! {
                        _ = self.stop.cancelled() => break,
                        _ = tokio::time::sleep(Duration::from_secs(backoff)) => {}
                    }
                    backoff = (backoff * 2).min(300);
                }
            }
        }
        self.plan.id
    }

    async fn drive(&self) -> Result<(), String> {
        self.plan.validate()?;
        let mut cursor = Cursor::load(&self.db, &self.plan).await?;
        if cursor.record.running() && !cursor.record.suspended() {
            // A failed write may have left a committed claim. Never infer
            // success or repeat the call on an ambiguous acknowledgement.
            cursor
                .record
                .interrupt_all(Timestamp::now(), "Unconfirmed outcome after storage error")?;
            cursor.commit(&self.db).await?;
        }
        while cursor.record.suspended() || !cursor.record.finished(&self.plan) {
            if cursor.record.suspended() {
                self.await_resolution(&mut cursor).await?;
                if self.stop.is_cancelled() {
                    return Ok(());
                }
                if !cursor.record.suspended() {
                    continue;
                }
                // A response continues the original attempt. Do not advance
                // the schedule clock or consume an event a second time.
                let _permit = tokio::select! {
                    biased;
                    _ = self.stop.cancelled() => continue,
                    _ = tokio::time::sleep(cursor.record.wait_remaining(Timestamp::now())) => continue,
                    permit = self.slots.acquire() => permit.map_err(|_| "schedule admission closed")?
                };
                let guard = if self.plan.on_change.is_some() {
                    self.latest_change_guard().await?.map(EvidenceGuard::Change)
                } else {
                    None
                };
                self.drive_app(&mut cursor, guard.as_ref(), tokio::time::Instant::now())
                    .await?;
                continue;
            }
            let due = cursor.record.due(&self.plan).unwrap_or(Timestamp::MIN);
            while due > Timestamp::now() {
                // Recheck wall time after host sleep or a clock adjustment.
                let millis =
                    (due.as_millisecond() - Timestamp::now().as_millisecond()).clamp(1, 30000);
                tokio::select! {
                    _ = self.stop.cancelled() => return Ok(()),
                    _ = tokio::time::sleep(Duration::from_millis(millis as u64)) => {}
                }
            }
            if self.plan.team.is_some() {
                self.run_team(&mut cursor).await?;
                // A finished cycle can leave a future clock slot. A revoked
                // worker always cancels its token before returning.
                if self.stop.is_cancelled() {
                    return Ok(());
                }
                continue;
            }
            tokio::select! {
                biased;
                _ = self.stop.cancelled() => return Ok(()),
                result = self.wait_event(&cursor.record) => result?,
            }
            let _permit = tokio::select! {
                biased;
                _ = self.stop.cancelled() => return Ok(()),
                permit = self.slots.acquire() => permit.map_err(|_| "schedule admission closed")?
            };
            if !self.current().await {
                return Ok(());
            }
            let mut request = Dispatch::new(&self.plan);
            let now = Timestamp::now();
            if now < due {
                continue;
            }
            if self.plan.event_driven() {
                // A burst can advance the latest observation while this worker
                // queues for admission. Consume only the newest eligible event.
                let Some(event) = self.pending_event(&cursor.record).await? else {
                    continue;
                };
                if let Some(data) = event.evidence {
                    request.prompt.push_str("\n\n");
                    request.prompt.push_str(&data);
                }
                request.evidence = event.guard;
                cursor.record.claim_event(&self.plan, event.id, now)?;
            } else {
                cursor.record.claim(&self.plan, now)?;
            }
            // Keep the final policy check and durable claim on one side of an owner edit.
            let cfg = self.config.read().await;
            if self.stop.is_cancelled() || !authorized(&cfg, &self.plan, &self.plan.role) {
                return Ok(());
            }
            let claimed = tokio::time::Instant::now();
            cursor.commit(&self.db).await?;
            drop(cfg);
            if self.plan.app.is_some() {
                self.drive_app(&mut cursor, request.evidence.as_deref(), claimed)
                    .await?;
            } else {
                cursor.record.prepare(&mut request)?;
                let (outcome, detail) = self.execute_claim(request).await;
                cursor
                    .record
                    .finish(&self.plan, Timestamp::now(), outcome, detail)?;
                cursor.commit(&self.db).await?;
                self.publish(&cursor.record);
            }
        }
        // A completed plan stays dormant until its configuration changes.
        self.stop.cancelled().await;
        Ok(())
    }

    async fn drive_app(
        &self,
        cursor: &mut Cursor,
        guard: Option<&EvidenceGuard>,
        claimed: tokio::time::Instant,
    ) -> Result<(), String> {
        let policy = self.plan.app.as_ref().ok_or("missing app configuration")?;
        let end = self.execute_app(cursor, policy, guard, claimed).await?;
        cursor
            .record
            .finish_app(&self.plan, Timestamp::now(), end)?;
        cursor.commit(&self.db).await?;
        if !cursor.record.suspended() {
            self.publish(&cursor.record);
        }
        Ok(())
    }

    fn publish(&self, row: &ledger::Record) {
        if row.team.is_some() && row.completion(row.attempts).is_none() {
            return;
        }
        tracing::info!(schedule = %row.id, attempt = row.attempts,
            completion = ?row.completion(row.attempts), "scheduled run settled");
        if row
            .latest_change
            .as_ref()
            .is_some_and(|u| u.attempt == row.attempts)
        {
            let _ = self.changes.send(row.id.clone());
        }
        if let Some(update) = row.alerts.front().filter(|a| a.attempt == row.attempts) {
            let notice = ScheduleAlert::from_update(row, update);
            // A slow subscriber never delays a run. The inbox is durable.
            if self
                .notices
                .try_send((row.session.clone(), notice))
                .is_err()
            {
                tracing::warn!(schedule = %row.id, "live alert unavailable, retained in inbox");
            }
        }
    }

    async fn current(&self) -> bool {
        let cfg = self.config.read().await;
        !self.stop.is_cancelled() && authorized(&cfg, &self.plan, &self.plan.role)
    }

    async fn execute_claim(&self, request: Dispatch) -> (Outcome, String) {
        // Apps check the batch before each guest action. A plain subscriber
        // must also discard stale output before it can publish new findings.
        let change = match request.evidence.as_deref() {
            Some(EvidenceGuard::Change(guard)) => Some(guard.clone()),
            _ => None,
        };
        let (outcome, payload) = self.execute_until(request, None).await;
        if outcome == Outcome::Succeeded
            && let Some(guard) = change
            && !guard.current(&self.config, &self.db, &self.plan).await
        {
            return (Outcome::Cancelled, "Upstream evidence changed".into());
        }
        (outcome, payload.text)
    }

    async fn execute_until(
        &self,
        request: Dispatch,
        cycle_deadline: Option<tokio::time::Instant>,
    ) -> (Outcome, ToolPayload) {
        if let Some(guard) = &request.evidence {
            let current = tokio::select! {
                biased;
                _ = self.stop.cancelled() => false,
                valid = guard.current(&self.config, &self.db, &self.plan) => valid,
            };
            if !current {
                return (
                    Outcome::Cancelled,
                    "Schedule evidence expired or was revoked".into(),
                );
            }
        }
        if !self.current().await {
            return (
                Outcome::Cancelled,
                "Schedule disabled before dispatch".into(),
            );
        }
        let cancel = self.stop.child_token();
        let _guard = cancel.clone().drop_guard();
        let work = AssertUnwindSafe(async { (self.execute)(request, cancel.clone()).await })
            .catch_unwind();
        tokio::pin!(work);
        let per_task =
            tokio::time::Instant::now() + Duration::from_secs(u64::from(self.plan.timeout_secs));
        let deadline = cycle_deadline.map_or(per_task, |limit| limit.min(per_task));
        if deadline <= tokio::time::Instant::now() {
            return (Outcome::TimedOut, "Cycle deadline expired".into());
        }
        let interrupted = tokio::select! {
            biased;
            _ = self.stop.cancelled() => (Outcome::Cancelled, "Run cancelled".into()),
            _ = tokio::time::sleep_until(deadline) => (Outcome::TimedOut, "Run exceeded timeout".into()),
            result = &mut work => return match result {
                Ok(Ok(_)) if !self.current().await => (Outcome::Cancelled,"Schedule revoked during execution".into()),
                Ok(Ok(text)) => (Outcome::Succeeded,text),
                Ok(Err(error)) => (Outcome::Failed,error.into()),
                Err(_) => (Outcome::Failed,"Scheduled executor panicked".into()),
            }
        };
        cancel.cancel();
        let _ = tokio::time::timeout(Duration::from_secs(2), work).await;
        interrupted
    }
}

#[cfg(test)]
mod tests;
