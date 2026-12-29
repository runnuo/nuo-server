//! A durable app cycle is one schedule attempt. Each requested child gets a
//! reservation in a durable wave before admission. No recovery replays it.
use super::{
    Dispatch, EvidenceGuard, Worker,
    ledger::{Cursor, Outcome, Record},
};
use crate::workflows::map_read_status;
pub(super) use crate::workflows::{attestation, validate_action};
use futures::future::join_all;
use jiff::Timestamp;
use nuo_agent::spawn::ScheduledMeter;
use nuo_app_sdk::{Action, Event, Finding, MAX_STATE, Observation, Receipt, Run};
use nuo_persistence::config::{AppPlan, Schedule};
use nuo_plugin_host::app::Package;
use nuo_protocol::workflow::{Choice, HumanWait};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeSet;
use std::sync::Arc;
use tokio::time::{Duration, Instant};
mod wait;
use wait::Suspension;

#[derive(Clone, Copy)]
struct Deadline(Option<Instant>);
impl Deadline {
    fn expired(self) -> bool {
        self.0.is_some_and(|end| Instant::now() >= end)
    }
    fn timeout() -> End {
        End::Stop(Outcome::TimedOut, "Application cycle exceeded timeout")
    }
}

pub(super) enum End {
    Suspended,
    Stop(Outcome, &'static str),
    Commit {
        state: Value,
        report: String,
        success: bool,
        findings: Vec<Finding>,
        structured: Option<nuo_protocol::plugin::report::WorkflowReport>,
    },
}

fn failed(reason: &'static str) -> End {
    End::Stop(Outcome::Failed, reason)
}

#[derive(Clone, Copy)]
struct BatchContext<'a> {
    policy: &'a AppPlan,
    guard: Option<&'a EvidenceGuard>,
    deadline: Deadline,
    diagnostics: bool,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Pending {
    Run,
    Read,
    Tool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Charge {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    read_status: Option<nuo_agent::spawn::ReadStatus>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    missing_price: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    outcome: Option<Outcome>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    elapsed_ms: Option<u64>,
    cycle: u64,
    task: u64,
    role: String,
    requests: u64,
    tokens: u64,
    cost_nano_usd: u64,
    incomplete: bool,
}

// Eight full 16-task cycles fit even when all batches are saturated.
const CHARGES: usize = 128;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Checkpoint {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    suspension: Option<Box<Suspension>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    charges: Vec<Charge>,
    pub id: String,
    pub state_version: u32,
    pub(super) revision: String,
    pub(super) state: Value,
    tasks: u64,
    checks: u64,
    #[serde(default, skip_serializing_if = "is_zero")]
    tools: u64,
    pending: Option<Pending>,
    requests: u64,
    tokens: u64,
    cost_nano_usd: u64,
    incomplete: bool,
}

fn is_zero(v: &u64) -> bool {
    *v == 0
}

impl Checkpoint {
    pub fn new(policy: &AppPlan) -> Self {
        Self {
            suspension: None,
            charges: vec![],
            id: policy.id.clone(),
            state_version: policy.state_version,
            revision: policy.sha256.clone(),
            state: Value::Null,
            tasks: 0,
            checks: 0,
            tools: 0,
            pending: None,
            requests: 0,
            tokens: 0,
            cost_nano_usd: 0,
            incomplete: false,
        }
    }
    pub fn valid(&self, row: &Record) -> bool {
        Schedule::valid_topic(&self.id)
            && self
                .suspension
                .as_ref()
                .is_none_or(|s| self.pending.is_none() && s.valid(row))
            && self.state_version > 0
            && self.revision.len() == 64
            && self
                .revision
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            && self.state.to_string().len() <= MAX_STATE
            && self.charges.len() <= CHARGES
            && self.charges.iter().all(|c| {
                c.cycle > 0
                    && c.cycle <= row.attempts
                    && c.task > 0
                    && c.task <= self.tasks
                    && !c.role.is_empty()
                    && c.cost_nano_usd <= self.cost_nano_usd
            })
            && self
                .charges
                .windows(2)
                .all(|pair| pair[0].task < pair[1].task && pair[0].cycle <= pair[1].cycle)
            && self.tasks <= row.attempts.saturating_mul(16)
            && self.checks <= row.attempts.saturating_mul(8)
            && self.tools <= row.attempts.saturating_mul(32)
            && match self.pending {
                None => true,
                Some(Pending::Run) => row.active.is_some() && self.tasks > 0,
                Some(Pending::Read) => row.active.is_some() && self.checks > 0,
                Some(Pending::Tool) => row.active.is_some() && self.tools > 0,
            }
            && row.goal.is_none()
            && row.team.is_none()
    }
    fn allowance(&self, policy: &AppPlan, cycle: u64) -> Option<u64> {
        let total = policy
            .max_cost_nano_usd
            .map(|limit| limit.saturating_sub(self.cost_nano_usd));
        let round = policy.cycle_budget_nano_usd.map(|limit| {
            self.charges
                .iter()
                .filter(|c| c.cycle == cycle)
                .fold(limit, |left, c| {
                    if c.incomplete {
                        0
                    } else {
                        left.saturating_sub(c.cost_nano_usd)
                    }
                })
        });
        [total, round, policy.task_budget_nano_usd]
            .into_iter()
            .flatten()
            .min()
            .map(|left| if self.incomplete { 0 } else { left })
    }
    pub fn finish(&mut self, cycle: u64, outcome: Outcome) {
        self.suspension = None;
        if matches!(self.pending.take(), Some(Pending::Run)) {
            self.incomplete = true;
            for charge in self
                .charges
                .iter_mut()
                .rev()
                .take_while(|c| c.cycle == cycle && c.outcome.is_none() && c.incomplete)
            {
                charge.outcome = Some(outcome);
            }
        }
    }
}

fn checkpoint(cursor: &mut Cursor) -> Result<&mut Checkpoint, String> {
    cursor
        .record
        .app
        .as_mut()
        .ok_or_else(|| "missing app checkpoint".into())
}

pub(super) fn authorized_package(
    plan: &Schedule,
    policy: &AppPlan,
    manifest: &nuo_plugin_host::app::Manifest,
) -> bool {
    manifest.id == policy.id
        && manifest.state_version == policy.state_version
        && manifest
            .roles
            .iter()
            .all(|role| role == &plan.role || policy.delegates.contains(role))
}

pub(super) fn cycle_event(
    plan: &Schedule,
    policy: &AppPlan,
    cycle: u64,
    state: Value,
    started: i64,
    change: Option<nuo_app_sdk::Change>,
    abi: u32,
) -> Event {
    Event {
        change,
        abi,
        instance: plan.id.clone(),
        cycle,
        started,
        now: started,
        interval_secs: plan.every_secs,
        objective: plan.prompt.clone(),
        settings: policy.settings.clone(),
        state,
        remaining: policy.max_tasks,
        pages: policy.pages.clone(),
        results: Vec::new(),
    }
}

impl Worker {
    pub(super) async fn execute_app(
        &self,
        cursor: &mut Cursor,
        policy: &AppPlan,
        guard: Option<&EvidenceGuard>,
        claimed: Instant,
    ) -> Result<End, String> {
        // A process restart never gives a suspended cycle a fresh budget.
        let started = cursor
            .record
            .active
            .as_ref()
            .ok_or("missing app claim")?
            .started;
        let (expires, deadline) = match policy.cycle_timeout_secs {
            None => (None, Deadline(None)),
            Some(secs) => {
                let budget = Duration::from_secs(secs.into());
                let expires = started.checked_add(budget).map_err(|e| e.to_string())?;
                let remaining = Duration::try_from(expires.duration_since(Timestamp::now()))
                    .unwrap_or_default();
                (
                    Some(expires),
                    Deadline(Some((Instant::now() + remaining).min(claimed + budget))),
                )
            }
        };
        if deadline.expired() {
            return Ok(Deadline::timeout());
        }
        let id = policy.sha256.clone();
        let loaded = tokio::task::spawn_blocking(move || Package::open(&id)).await;
        let Ok(Ok(package)) = loaded else {
            return Ok(failed("Application unavailable or invalid"));
        };
        let manifest = &package.manifest;
        if !authorized_package(&self.plan, policy, manifest) {
            return Ok(failed("Application identity or grant mismatch"));
        }
        let change = match (self.plan.on_change.as_deref(), guard) {
            (Some(source), Some(EvidenceGuard::Change(g)))
                if manifest.change_keys && g.source_id() == source =>
            {
                Some(g.hint())
            }
            (None, None) => None,
            (Some(_), None) if cursor.record.suspended() => {
                return Ok(End::Stop(Outcome::Cancelled, "Upstream evidence withdrawn"));
            }
            _ => return Ok(failed("Application does not accept this change trigger")),
        };
        let package = Arc::new(package);
        let (mut event, mut checks) =
            if let Some(suspension) = checkpoint(cursor)?.suspension.take() {
                let cfg = self.config.read().await;
                if !suspension.matches(&cfg, &self.plan)?
                    || !suspension.same_source(guard)?
                    || suspension.event.abi != package.manifest.abi
                {
                    return Ok(End::Stop(
                        Outcome::Cancelled,
                        "Workflow approval context changed",
                    ));
                }
                let Some(resumed) =
                    suspension.resume(Timestamp::now(), package.manifest.receipt_diagnostics)
                else {
                    return Ok(Deadline::timeout());
                };
                resumed
            } else {
                (
                    cycle_event(
                        &self.plan,
                        policy,
                        cursor.record.attempts,
                        checkpoint(cursor)?.state.clone(),
                        jiff::Timestamp::now().as_second(),
                        change,
                        package.manifest.abi,
                    ),
                    BTreeSet::new(),
                )
            };
        let mut cycle_tools = event.results.iter().filter(|r| r.tool.is_some()).count() as u32;
        let mut cycle_human_prompts = event
            .results
            .iter()
            .filter(|r| r.human_choice.is_some() || r.human_form.is_some())
            .count() as u32;
        loop {
            if deadline.expired() {
                return Ok(Deadline::timeout());
            }
            event.now = jiff::Timestamp::now().as_second();
            let engine = package.clone();
            let result = tokio::task::spawn_blocking(move || {
                let action = engine.decide(&event);
                (event, action)
            })
            .await;
            let Ok((input, Ok(action))) = result else {
                return Ok(failed("Application failed to produce a valid action"));
            };
            event = input;
            if !nuo_plugin_host::app::present(&policy.sha256).await || !self.current().await {
                return Ok(End::Stop(Outcome::Cancelled, "Application disabled"));
            }
            if let Some(guard) = guard
                && !guard.current(&self.config, &self.db, &self.plan).await
            {
                return Ok(End::Stop(Outcome::Cancelled, "Upstream evidence changed"));
            }
            if deadline.expired() {
                return Ok(Deadline::timeout());
            }
            if let Err(reason) = validate_action(&action, &package.manifest.roles, &event) {
                return Ok(failed(reason));
            }
            let diagnostics = package.manifest.receipt_diagnostics;
            let runs = match action {
                Action::Commit {
                    state,
                    report,
                    success,
                    findings,
                    structured_report,
                } => {
                    let structured = match structured_report {
                        Some(sr) => {
                            let archived = self
                                .load_cited_archived_reports(
                                    &sr,
                                    event.cycle,
                                    &cursor.record.history,
                                )
                                .await?;
                            let mut prior: Vec<&nuo_protocol::plugin::report::WorkflowReport> =
                                cursor
                                    .record
                                    .history
                                    .iter()
                                    .filter_map(|r| r.structured.as_ref())
                                    .collect();
                            prior.extend(archived.iter());
                            match attestation::verify_structured_report(sr, success, &event, &prior)
                            {
                                Ok(valid) => Some(valid),
                                Err(reason) => return Ok(failed(reason)),
                            }
                        }
                        None => None,
                    };
                    return Ok(End::Commit {
                        state,
                        report,
                        success,
                        findings,
                        structured,
                    });
                }
                Action::Read { role, url } => {
                    if !checks.insert(url.clone()) {
                        return Ok(failed("Undeclared or repeated app read"));
                    }
                    let mut request = Dispatch::new(&self.plan);
                    request.evidence = guard.cloned().map(Box::new);
                    request.role = role;
                    request.watch_url = Some(url);
                    if let Some(end) = self
                        .wave(
                            cursor,
                            &mut event,
                            vec![request],
                            Pending::Read,
                            deadline,
                            diagnostics,
                        )
                        .await?
                    {
                        return Ok(end);
                    }
                    continue;
                }
                Action::Tool {
                    role,
                    tool,
                    arguments,
                } => {
                    if cycle_tools >= crate::workflows::runner::MAX_WORKFLOW_TOOLS {
                        return Ok(failed("Application deterministic tool budget exhausted"));
                    }
                    cycle_tools += 1;
                    let mut request = Dispatch::new(&self.plan);
                    request.evidence = guard.cloned().map(Box::new);
                    request.role = role;
                    request.prompt = format!("Deterministic tool invocation: {tool}");
                    request.tool_call = Some((tool, arguments));
                    if let Some(end) = self
                        .wave(
                            cursor,
                            &mut event,
                            vec![request],
                            Pending::Tool,
                            deadline,
                            diagnostics,
                        )
                        .await?
                    {
                        return Ok(end);
                    }
                    continue;
                }
                question @ (Action::AwaitHuman { .. } | Action::AwaitForm { .. }) => {
                    if cycle_human_prompts >= crate::workflows::runner::MAX_WORKFLOW_HUMAN_PROMPTS {
                        return Ok(failed("Application human prompt limit exhausted"));
                    }
                    cycle_human_prompts += 1;
                    if let Some(secs) = policy.human_wait_secs {
                        let now = Timestamp::now();
                        let until = now
                            .checked_add(Duration::from_secs(secs.into()))
                            .map_err(|e| e.to_string())?;
                        let until = expires.map_or(until, |limit| limit.min(until));
                        if now >= until {
                            return Ok(Deadline::timeout());
                        }
                        let Ok(wait) = wait::question(question, now, until) else {
                            return Ok(failed("Invalid workflow question"));
                        };
                        let cfg = self.config.read().await;
                        if !super::authorized(&cfg, &self.plan, &self.plan.role) {
                            return Ok(End::Stop(Outcome::Cancelled, "Application disabled"));
                        }
                        let pending =
                            Suspension::new(wait, event, checks, guard, &cfg, &self.plan)?;
                        if !pending.valid(&cursor.record) {
                            return Ok(failed("Invalid workflow suspension"));
                        }
                        checkpoint(cursor)?.suspension = Some(Box::new(pending));
                        return Ok(End::Suspended);
                    }
                    // Existing unattended plans never fabricate human approval.
                    let observed_at = diagnostics.then(|| jiff::Timestamp::now().as_second());
                    event.results.push(Receipt {
                        role: "human".into(),
                        answer: None,
                        observation: None,
                        read_status: None,
                        observed_at,
                        tool: None,
                        ok: Some(false),
                        human_choice: None,
                        human_form: None,
                        artifact: None,
                    });
                    continue;
                }
                Action::Run { role, prompt } => vec![Run { role, prompt }],
                Action::Batch { runs } => runs,
            };
            let ctx = BatchContext {
                policy,
                guard,
                deadline,
                diagnostics,
            };
            if let Some(end) = self.run_batch(cursor, &mut event, runs, ctx).await? {
                return Ok(end);
            }
        }
    }

    // The outer worker owns one permit. Never wait for additional permits
    // while holding it. A capped schedule settles usage before the next child.
    async fn run_batch(
        &self,
        cursor: &mut Cursor,
        event: &mut Event,
        runs: Vec<Run>,
        ctx: BatchContext<'_>,
    ) -> Result<Option<End>, String> {
        let BatchContext {
            policy,
            guard,
            deadline,
            diagnostics,
        } = ctx;
        let mut runs = runs.into_iter();
        while runs.len() != 0 {
            if !nuo_plugin_host::app::present(&policy.sha256).await || !self.current().await {
                return Ok(Some(End::Stop(Outcome::Cancelled, "Application disabled")));
            }
            let app = checkpoint(cursor)?;
            let remaining = app.allowance(policy, event.cycle);
            if remaining == Some(0) {
                return Ok(Some(failed("Application budget exhausted or incomplete")));
            }
            let mut permits = Vec::new();
            if policy.max_cost_nano_usd.is_none() && policy.cycle_budget_nano_usd.is_none() {
                for _ in 1..runs.len() {
                    let Ok(permit) = self.slots.clone().try_acquire_owned() else {
                        break;
                    };
                    permits.push(permit);
                }
            }
            let requests = runs
                .by_ref()
                .take(1 + permits.len())
                .map(|run| {
                    let mut request = Dispatch::new(&self.plan);
                    request.evidence = guard.cloned().map(Box::new);
                    request.role = run.role;
                    request.prompt = run.prompt;
                    let meter = ScheduledMeter::new(remaining);
                    meter.observe_single_read();
                    request.meter = Some(meter);
                    request
                })
                .collect();
            if let Some(end) = self
                .wave(cursor, event, requests, Pending::Run, deadline, diagnostics)
                .await?
            {
                return Ok(Some(end));
            }
        }
        Ok(None)
    }

    async fn wave(
        &self,
        cursor: &mut Cursor,
        event: &mut Event,
        requests: Vec<Dispatch>,
        kind: Pending,
        deadline: Deadline,
        diagnostics: bool,
    ) -> Result<Option<End>, String> {
        if deadline.expired() {
            return Ok(Some(Deadline::timeout()));
        }
        let app = checkpoint(cursor)?;
        let count = requests.len() as u32;
        let counter = match kind {
            Pending::Run => {
                event.remaining = event
                    .remaining
                    .checked_sub(count)
                    .ok_or("app task budget exhausted")?;
                &mut app.tasks
            }
            Pending::Read => &mut app.checks,
            Pending::Tool => &mut app.tools,
        };
        *counter = counter
            .checked_add(u64::from(count))
            .ok_or("app counter exhausted")?;
        if matches!(kind, Pending::Run) {
            for (index, request) in requests.iter().enumerate() {
                app.charges.push(Charge {
                    read_status: None,
                    missing_price: false,
                    outcome: None,
                    elapsed_ms: None,
                    cycle: event.cycle,
                    task: app.tasks - u64::from(count) + index as u64 + 1,
                    role: request.role.clone(),
                    requests: 0,
                    tokens: 0,
                    cost_nano_usd: 0,
                    incomplete: true,
                });
            }
            app.charges
                .drain(..app.charges.len().saturating_sub(CHARGES));
        }
        app.pending = Some(kind);
        cursor.commit(&self.db).await?;
        let results = join_all(requests.into_iter().map(|request| async move {
            let meter = request.meter.clone();
            let role = request.role.clone();
            let page = request.watch_url.clone();
            let tool = request.tool_call.as_ref().map(|(name, _)| name.clone());
            let start = Instant::now();
            let (outcome, detail) = self.execute_until(request, deadline.0).await;
            (meter, role, page, tool, outcome, detail, start.elapsed())
        }))
        .await;
        let app = checkpoint(cursor)?;
        app.pending = None;
        let mut cancelled = false;
        for (index, (meter, role, page, tool, outcome, payload, elapsed)) in
            results.into_iter().enumerate()
        {
            cancelled |= outcome == Outcome::Cancelled;
            if let Some(m) = &meter {
                let usage = m.snapshot();
                let position = app.charges.len() - count as usize + index;
                let charge = &mut app.charges[position];
                charge.read_status = m.read_status();
                charge.missing_price = m.missing_price();
                charge.outcome = Some(outcome);
                charge.elapsed_ms = Some(elapsed.as_millis().try_into().unwrap_or(u64::MAX));
                charge.requests = usage.requests;
                charge.tokens = usage.tokens;
                charge.cost_nano_usd = usage.cost_nano_usd;
                charge.incomplete = usage.incomplete;
                app.requests = app.requests.saturating_add(usage.requests);
                app.tokens = app.tokens.saturating_add(usage.tokens);
                app.cost_nano_usd = app.cost_nano_usd.saturating_add(usage.cost_nano_usd);
                app.incomplete |= usage.incomplete;
            }
            let detail = payload.text;
            let ok = outcome == Outcome::Succeeded;
            let is_page_read = page.is_some();
            if let Some(tool_name) = tool {
                let observed_at = diagnostics.then(|| jiff::Timestamp::now().as_second());
                event.push_tool_result(
                    role,
                    tool_name,
                    ok,
                    detail,
                    payload.structured,
                    observed_at,
                );
                continue;
            }
            let observation = if !ok {
                None
            } else if let Some(url) = page {
                (detail.len() == 64 && detail.bytes().all(|b| b.is_ascii_hexdigit())).then(|| {
                    Observation {
                        url,
                        digest: detail.clone(),
                        quoted_fields: vec![],
                    }
                })
            } else {
                meter.as_ref().and_then(|m| {
                    m.observed_article().map(|(url, digest)| Observation {
                        url,
                        digest,
                        quoted_fields: m.quoted_fields(),
                    })
                })
            };
            let answer = (ok && meter.is_some() && detail.len() <= 16384).then_some(detail);
            let (read_status, observed_at) = if diagnostics {
                let status = if is_page_read {
                    Some(if observation.is_some() {
                        nuo_app_sdk::ReadStatus::Confirmed
                    } else {
                        nuo_app_sdk::ReadStatus::InvalidArticle
                    })
                } else {
                    meter
                        .as_ref()
                        .and_then(ScheduledMeter::read_status)
                        .map(map_read_status)
                };
                let observed = meter
                    .as_ref()
                    .and_then(ScheduledMeter::observed_at)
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
        cursor.commit(&self.db).await?;
        Ok(if cancelled {
            Some(End::Stop(Outcome::Cancelled, "Application cancelled"))
        } else if deadline.expired() {
            Some(Deadline::timeout())
        } else {
            None
        })
    }

    async fn load_cited_archived_reports(
        &self,
        sr: &nuo_app_sdk::StructuredReport,
        event_cycle: u64,
        hot_history: &std::collections::VecDeque<super::ledger::Report>,
    ) -> Result<Vec<nuo_protocol::plugin::report::WorkflowReport>, String> {
        let missing = attestation::missing_historical_cycles(
            sr,
            event_cycle,
            hot_history.iter().filter_map(|r| r.structured.as_ref()),
        );
        if missing.is_empty() {
            return Ok(Vec::new());
        }
        let keys: Vec<String> = missing
            .into_iter()
            .map(|cycle| super::ledger::archive_key(&self.plan.id, cycle))
            .collect();
        let rows = nuo_persistence::db::read_store(&self.db, move |reader| {
            let mut found = Vec::new();
            for key in keys {
                if let Some(raw) = reader.get_kv(&key).map_err(|e| e.to_string())? {
                    found.push((key, raw));
                }
            }
            Ok(found)
        })
        .await?;
        let mut reports = Vec::new();
        for (key, raw) in rows {
            if let Ok(entry) = super::ledger::ArchivedReport::parse(&key, &raw)
                && let Some(structured) = entry.report.structured
            {
                reports.push(structured);
            }
        }
        Ok(reports)
    }
}

impl Checkpoint {
    pub(super) fn usage(&self) -> nuo_protocol::plugin::runtime::WorkflowUsage {
        use nuo_agent::spawn::ReadStatus;
        use nuo_protocol::plugin::runtime::{ReadResult, TaskSample, WorkflowUsage};
        WorkflowUsage {
            tasks: self.tasks,
            requests: self.requests,
            tokens: self.tokens,
            cost_nano_usd: self.cost_nano_usd,
            incomplete: self.incomplete,
            recent_tasks: self
                .charges
                .iter()
                .rev()
                .take(4)
                .map(|c| TaskSample {
                    cycle: c.cycle,
                    task: c.task,
                    outcome: c.outcome,
                    elapsed_ms: c.elapsed_ms,
                    missing_price: c.missing_price,
                    incomplete: c.incomplete,
                    tokens: c.tokens,
                    cost_nano_usd: c.cost_nano_usd,
                    read_status: c.read_status.map(|r| match r {
                        ReadStatus::Confirmed => ReadResult::Confirmed,
                        ReadStatus::NotCalled => ReadResult::NotCalled,
                        ReadStatus::Truncated => ReadResult::Truncated,
                        ReadStatus::InvalidArticle => ReadResult::InvalidArticle,
                        ReadStatus::InvalidSequence => ReadResult::InvalidSequence,
                    }),
                })
                .collect(),
        }
    }
}

#[cfg(test)]
mod tests;
