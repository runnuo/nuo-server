//! Durable cursor and bounded reports for one owner-defined schedule.
//! Only the daemon holding the instance lock may recover an unfinished claim.
mod app;
#[cfg(test)]
mod event_tests;
mod goal;
use super::{
    goals::Decision,
    tracking::{Finding, Memory, Review},
};
use goal::GoalState;
use jiff::Timestamp;
use nuo_persistence::{
    config::{Notify, Schedule},
    db::{PersistenceHandle, read_store},
};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Reason {
    Stopped,
    BudgetExhausted,
    Completed,
    ReportFailed,
    CycleCostLimit,
    TotalCostLimit,
    CostUnknown,
}

pub(super) const PREFIX: &str = "schedule:v1:";
pub(super) const ARCHIVE_PREFIX: &str = "schedule:archive:v1:";
const REPORT_LIMIT: usize = 16 * 1024;
pub(super) const HISTORY: usize = 10;
pub(super) const ARCHIVE_LIMIT: usize = 200;
const ARCHIVE_VERSION: u32 = 1;

pub(super) fn archive_prefix(id: &str) -> String {
    format!("{ARCHIVE_PREFIX}{id}:")
}

pub(super) fn archive_key(id: &str, attempt: u64) -> String {
    format!("{ARCHIVE_PREFIX}{id}:{attempt:020}")
}

/// Cold-tier retained report evicted from the hot 10-run `Record.history` window.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ArchivedReport {
    pub version: u32,
    pub id: String,
    pub report: Report,
}

impl ArchivedReport {
    pub fn parse(key: &str, raw: &str) -> Result<Self, String> {
        let entry: Self = serde_json::from_str(raw)
            .map_err(|e| format!("invalid archived schedule report {key}: {e}"))?;
        if entry.version != ARCHIVE_VERSION
            || !Schedule::valid_topic(&entry.id)
            || entry.report.attempt.number == 0
            || archive_key(&entry.id, entry.report.attempt.number) != key
        {
            return Err(format!("invalid archived schedule report {key}"));
        }
        if let Some(structured) = &entry.report.structured {
            structured.validate()?;
        }
        Ok(entry)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Record {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<super::app::Checkpoint>,
    pub id: String,
    pub session: String,
    pub role: String,
    pub at: Option<Timestamp>,
    pub every_secs: Option<u32>,
    pub next_due: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_event: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_change: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub consumed: Option<EventId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory: Option<Memory>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal: Option<GoalState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team: Option<super::team::State>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_change: Option<Update>,
    #[serde(default, skip_serializing_if = "VecDeque::is_empty")]
    pub alerts: VecDeque<Update>,
    pub attempts: u64,
    pub active: Option<Attempt>,
    pub history: VecDeque<Report>,
    /// Transient reports evicted from `history` awaiting atomic cold-archive write in `Cursor::commit`.
    #[serde(skip)]
    evicted: Vec<Report>,
}

/// Durable event marker consumed in the same write as the attempt.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum EventId {
    Signal(String),
    Change(u64),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Update {
    pub attempt: u64,
    pub at: Timestamp,
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "super::tracking::stored_changes"
    )]
    pub findings: Vec<Finding>,
}

impl Update {
    pub fn split(mut self, notify: Notify, completion: bool) -> (Option<Self>, Option<Self>) {
        let change = (!self.findings.is_empty()).then(|| self.clone());
        match notify {
            Notify::Off => return (change, None),
            Notify::High => self.findings.retain(Finding::high),
            Notify::All => {}
        }
        let alert = (completion || !self.findings.is_empty()).then_some(self);
        (change, alert)
    }

    pub fn high(&self) -> usize {
        self.findings.iter().filter(|f| f.high()).count()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Attempt {
    pub number: u64,
    pub due: Timestamp,
    pub started: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event: Option<EventId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focus: Option<Decision>,
}

pub(super) use nuo_protocol::plugin::runtime::WorkflowOutcome as Outcome;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Report {
    pub attempt: Attempt,
    pub finished: Timestamp,
    pub outcome: Outcome,
    pub detail: String,
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changed: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<Decision>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review: Option<Review>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub structured: Option<nuo_protocol::plugin::report::WorkflowReport>,
}

/// All evidence from one accepted answer. Only controller turns have a
/// decision and only specialists carry a review back to the controller.
#[derive(Default)]
struct Observation {
    changes: Vec<Finding>,
    review: Option<Review>,
    decision: Option<Decision>,
}

impl Record {
    pub fn new(plan: &Schedule, now: Timestamp) -> Self {
        Self {
            app: plan.app.as_ref().map(super::app::Checkpoint::new),
            id: plan.id.clone(),
            session: plan.session.clone(),
            role: plan.role.clone(),
            at: plan.at,
            every_secs: plan.every_secs,
            next_due: (!plan.event_driven()).then_some(plan.at.unwrap_or(now)),
            on_event: plan.on_event.clone(),
            on_change: plan.on_change.clone(),
            consumed: None,
            memory: plan
                .tracking
                .filter(|_| plan.team.is_none())
                .map(|_| Memory::default()),
            goal: GoalState::new(plan),
            team: super::team::State::new(plan, now),
            latest_change: None,
            alerts: VecDeque::new(),
            attempts: 0,
            active: None,
            history: VecDeque::new(),
            evicted: Vec::new(),
        }
    }

    pub fn matches(&self, plan: &Schedule) -> bool {
        self.app.as_ref().map(|a| (&a.id, a.state_version))
            == plan.app.as_ref().map(|a| (&a.id, a.state_version))
            && self.id == plan.id
            && self.session == plan.session
            && (self.role == plan.role
                || self
                    .app
                    .as_ref()
                    .is_some_and(|a| super::revision::same_primary(&a.revision, &self.role, plan)))
            && self.at == plan.at
            && self.every_secs == plan.every_secs
            && self.on_event == plan.on_event
            && self.on_change == plan.on_change
            && (self.memory.is_some() || self.team.is_some()) == plan.tracking.is_some()
            && self
                .team
                .as_ref()
                .map_or_else(|| plan.team.is_none(), |t| t.matches(plan))
            && self
                .goal
                .as_ref()
                .map_or_else(|| plan.goal.is_none(), |g| g.matches(plan))
    }

    pub fn finished(&self, plan: &Schedule) -> bool {
        plan.max_runs
            .is_some_and(|cap| self.attempts >= u64::from(cap))
            || (!plan.event_driven() && self.next_due.is_none())
    }

    pub fn due(&self, plan: &Schedule) -> Option<Timestamp> {
        if self.running() || self.finished(plan) {
            return None;
        }
        let due = self
            .team
            .as_ref()
            .and_then(|team| team.deferred_until())
            .or(self.next_due);
        due.max(self.backoff_until(plan))
    }

    // Derive the delay from durable outcomes. Never mutate the clock anchor
    // or turn a consumed event into a retry.
    pub fn backoff_until(&self, plan: &Schedule) -> Option<Timestamp> {
        let base = plan.app.as_ref()?.failure_backoff_secs?;
        let failures = self
            .history
            .iter()
            .take_while(|h| {
                matches!(
                    h.outcome,
                    Outcome::Failed | Outcome::TimedOut | Outcome::Interrupted
                )
            })
            .count();
        let exponent = failures.checked_sub(1)?.min(HISTORY - 1);
        let seconds = (u64::from(base) << exponent).min(3600);
        let last = self.history.front()?.finished;
        Some(
            Timestamp::new(last.as_second() + seconds as i64, last.subsec_nanosecond())
                .unwrap_or(Timestamp::MAX),
        )
    }

    fn matches_trigger(&self, event: &EventId) -> bool {
        match (&self.on_event, &self.on_change, event) {
            (Some(_), None, EventId::Signal(token)) => !token.is_empty(),
            (None, Some(_), EventId::Change(attempt)) => *attempt > 0,
            _ => false,
        }
    }

    // A claim and its cursor are committed together. Dropping a damaged
    // cursor would allow a restart to dispatch the same event again.
    fn valid_event_cursor(&self) -> bool {
        let latest = self
            .active
            .as_ref()
            .or_else(|| self.history.front().map(|r| &r.attempt));
        if self.on_event.is_none() && self.on_change.is_none() {
            return self.consumed.is_none() && latest.is_none_or(|a| a.event.is_none());
        }
        if self.attempts == 0 {
            return latest.is_none() && self.consumed.is_none();
        }
        let (Some(event), Some(claim)) = (&self.consumed, latest) else {
            return false;
        };
        self.matches_trigger(event)
            && claim.number == self.attempts
            && claim.event.as_ref() == Some(event)
    }

    pub fn accepts(&self, event: &EventId) -> bool {
        if !self.matches_trigger(event) {
            return false;
        }
        match (&self.consumed, event) {
            (Some(EventId::Change(prev)), EventId::Change(next)) => next > prev,
            (Some(EventId::Signal(prev)), EventId::Signal(next)) => next != prev,
            (None, _) => true,
            _ => false,
        }
    }

    pub fn claim_event(
        &mut self,
        plan: &Schedule,
        event: EventId,
        now: Timestamp,
    ) -> Result<(), String> {
        if !plan.enabled
            || !self.matches(plan)
            || !self.accepts(&event)
            || self.active.is_some()
            || self.finished(plan)
            || self.due(plan).is_some_and(|due| now < due)
        {
            return Err("event is not eligible".into());
        }
        self.next_due = Some(
            Timestamp::new(
                now.as_second() + i64::from(plan.cooldown_secs.unwrap_or(60)),
                now.subsec_nanosecond(),
            )
            .map_err(|e| e.to_string())?,
        );
        self.consumed = Some(event.clone());
        self.begin(now, now, Some(event))
    }

    // Advance directly to the most recent missed slot without shifting the
    // cadence. The claim consumes the attempt even if the host subsequently dies.
    pub fn claim(&mut self, plan: &Schedule, now: Timestamp) -> Result<(), String> {
        let Some(due) = self.due(plan).filter(|t| *t <= now) else {
            return Err("schedule is not due".into());
        };
        if !self.matches(plan) || !plan.enabled || plan.event_driven() || self.team.is_some() {
            return Err("schedule identity changed or disabled".into());
        }
        if let Some(goal) = &mut self.goal {
            goal.notify = plan.tracking.ok_or("missing goal tracking")?.notify;
            return self.begin(due, now, None);
        }
        let due = self.latest_slot(self.next_due.unwrap_or(due), now)?;
        self.next_due = self.following(due)?;
        self.begin(due, now, None)
    }

    fn begin(
        &mut self,
        due: Timestamp,
        now: Timestamp,
        event: Option<EventId>,
    ) -> Result<(), String> {
        self.attempts = self
            .attempts
            .checked_add(1)
            .ok_or("attempt counter exhausted")?;
        self.active = Some(Attempt {
            number: self.attempts,
            due,
            started: now,
            event,
            focus: self.pending().cloned(),
        });
        Ok(())
    }

    pub(super) fn latest_slot(&self, due: Timestamp, now: Timestamp) -> Result<Timestamp, String> {
        let Some(step) = self.every_secs else {
            return Ok(due);
        };
        let interval = i128::from(step) * 1_000_000_000;
        if interval == 0 {
            return Err("invalid persisted schedule interval".into());
        }
        let elapsed = (now.as_nanosecond() - due.as_nanosecond()).max(0);
        Timestamp::from_nanosecond(due.as_nanosecond() + elapsed / interval * interval)
            .map_err(|e| e.to_string())
    }

    pub(super) fn following(&self, due: Timestamp) -> Result<Option<Timestamp>, String> {
        self.every_secs
            .map(|step| {
                Timestamp::new(due.as_second() + i64::from(step), due.subsec_nanosecond())
                    .map_err(|e| e.to_string())
            })
            .transpose()
    }

    /// Observation, change propagation, alert and report all commit with
    /// the same conditional write. Failed calls cannot modify memory.
    pub fn finish(
        &mut self,
        plan: &Schedule,
        now: Timestamp,
        outcome: Outcome,
        detail: String,
    ) -> Result<(), String> {
        if outcome != Outcome::Succeeded || self.memory.is_none() {
            return self.settle(now, outcome, detail);
        }
        let Some(tracking) = plan.tracking else {
            return Err("tracking configuration changed".into());
        };
        let mut detail = detail;
        let memory = self.memory.as_mut().ok_or("missing schedule memory")?;
        let attempt = self.active.as_ref().ok_or("no active schedule claim")?;
        let result = match &mut self.goal {
            Some(goal) => goal.observe(memory, attempt, &mut detail),
            None => memory.observe(&detail).map(|changes| Observation {
                changes,
                ..Default::default()
            }),
        };
        match result {
            Ok(obs) => self.record(now, outcome, detail, Some((obs, tracking.notify)), None),
            Err(error) => self.settle(
                now,
                Outcome::Failed,
                format!("Invalid observation: {error}"),
            ),
        }
    }

    pub fn completion(&self, attempt: u64) -> Option<Reason> {
        if attempt != self.attempts {
            return self
                .team
                .as_ref()?
                .previous_completion(attempt)
                .map(|(reason, _)| reason);
        }
        if let Some(state) = &self.team {
            return state.completion();
        }
        self.goal.as_ref()?.completion
    }

    pub fn settle(
        &mut self,
        now: Timestamp,
        outcome: Outcome,
        detail: String,
    ) -> Result<(), String> {
        self.record(now, outcome, detail, None, None)
    }

    fn record(
        &mut self,
        now: Timestamp,
        outcome: Outcome,
        mut detail: String,
        answer: Option<(Observation, Notify)>,
        structured: Option<nuo_protocol::plugin::report::WorkflowReport>,
    ) -> Result<(), String> {
        let attempt = self.active.take().ok_or("no active schedule claim")?;
        if let Some(app) = &mut self.app {
            app.finish(attempt.number, outcome);
        }
        let changed = answer.as_ref().map(|(obs, _)| obs.changes.len());
        let (obs, notify) = answer.unwrap_or_else(|| {
            // Recovery can reach the budget without a reply or live config.
            let notify = self.goal.as_ref().map_or(Notify::Off, |g| g.notify);
            (Observation::default(), notify)
        });
        let truncated = detail.len() > REPORT_LIMIT;
        detail.truncate(detail.floor_char_boundary(REPORT_LIMIT));
        let report = Report {
            attempt,
            finished: now,
            outcome,
            detail,
            truncated,
            changed,
            decision: obs.decision,
            review: obs.review,
            structured,
        };
        if let Some(goal) = &mut self.goal {
            (self.next_due, goal.completion) =
                goal.after(&report, self.every_secs.ok_or("missing goal cadence")?)?;
        } else if outcome != Outcome::Interrupted
            && let Some(next) = self.next_due.filter(|t| *t <= now)
        {
            // Fixed clocks skip ticks spent running. After a crash preserve
            // one catch-up for the offline period.
            self.next_due = self.following(self.latest_slot(next, now)?)?;
        }
        self.history.push_front(report);
        while self.history.len() > HISTORY {
            if let Some(old) = self.history.pop_back() {
                self.evicted.push(old);
            }
        }
        self.publish_observation(now, obs.changes, notify);
        Ok(())
    }

    // Only real changes wake followers. A completion and its filtered
    // findings share one inbox entry and one acknowledgement.
    pub(super) fn publish_observation(
        &mut self,
        now: Timestamp,
        findings: Vec<Finding>,
        notify: Notify,
    ) {
        let update = Update {
            attempt: self.attempts,
            at: now,
            findings,
        };
        let (change, alert) = update.split(notify, self.completion(self.attempts).is_some());
        if let Some(change) = change {
            self.latest_change = Some(change);
        }
        if let Some(alert) = alert {
            self.alerts.push_front(alert);
            self.alerts.truncate(HISTORY);
        }
    }

    pub fn parse(key: &str, raw: &str) -> Result<Self, String> {
        let mut record: Self =
            serde_json::from_str(raw).map_err(|e| format!("invalid schedule ledger {key}: {e}"))?;
        if key.strip_prefix(PREFIX) != Some(record.id.as_str())
            || !Schedule::valid_topic(&record.id)
            || !record.valid_event_cursor()
            || record.every_secs == Some(0)
            || record.app.as_ref().is_some_and(|a| !a.valid(&record))
            || record
                .goal
                .as_ref()
                .is_some_and(|g| g.validate(&record).is_err())
            || record
                .latest_change
                .as_ref()
                .is_some_and(|u| u.findings.is_empty())
            || record
                .alerts
                .iter()
                .any(|u| u.findings.is_empty() && record.completion(u.attempt).is_none())
            || record.history.len() > HISTORY
            || record.alerts.len() > HISTORY
            || record
                .alerts
                .iter()
                .chain(&record.latest_change)
                .any(|update| {
                    (record.memory.is_none() && record.team.is_none())
                        || update.attempt == 0
                        || update.attempt > record.attempts
                })
            || record
                .active
                .as_ref()
                .is_some_and(|claim| claim.number != record.attempts)
        {
            return Err(format!("invalid schedule ledger {key}"));
        }
        if let Some(team) = &record.team {
            team.validate(&record)?;
        }
        for report in &mut record.history {
            if let Some(structured) = &report.structured {
                structured.validate()?;
            }
            match (&report.attempt.focus, report.outcome, &mut report.review) {
                (Some(Decision::Delegate { key, .. }), Outcome::Succeeded, Some(review)) => {
                    review.validate(key)?
                }
                (Some(Decision::Delegate { .. }), Outcome::Succeeded, None) | (_, _, Some(_)) => {
                    return Err("invalid specialist review".into());
                }
                _ => {}
            }
        }
        Ok(record)
    }
}

/// Preserve the original bytes for CAS, including across serialization changes.
pub(super) struct Cursor {
    pub record: Record,
    saved: Option<String>,
}

impl Cursor {
    pub async fn load(db: &PersistenceHandle, plan: &Schedule) -> Result<Self, String> {
        if let Some(cursor) = Self::existing(db, plan).await? {
            return Ok(cursor);
        }
        let mut cursor = Self {
            record: Record::new(plan, Timestamp::now()),
            saved: None,
        };
        cursor.commit(db).await?;
        Ok(cursor)
    }

    /// A reply can only consume a prior claim. Never recreate a removed
    /// ledger when an owner submits an obsolete preview.
    pub async fn existing(db: &PersistenceHandle, plan: &Schedule) -> Result<Option<Self>, String> {
        let key = format!("{PREFIX}{}", plan.id);
        let query = key.clone();
        let Some(raw) =
            read_store(db, move |r| r.get_kv(&query).map_err(|e| e.to_string())).await?
        else {
            return Ok(None);
        };
        let record = Record::parse(&key, &raw)?;
        if !record.matches(plan) {
            return Err(
                "session, role, trigger, tracking mode, goal or team changed, use a new schedule id"
                    .into(),
            );
        }
        Ok(Some(Self {
            record,
            saved: Some(raw),
        }))
    }

    pub async fn commit(&mut self, db: &PersistenceHandle) -> Result<(), String> {
        let key = format!("{PREFIX}{}", self.record.id);
        let next = serde_json::to_string(&self.record).map_err(|e| e.to_string())?;
        let swapped = if self.record.evicted.is_empty() {
            db.compare_exchange_kv(key, self.saved.clone(), next.clone())
                .await
                .map_err(|e| e.to_string())?
        } else {
            let mut archive_entries = Vec::with_capacity(self.record.evicted.len());
            for report in &self.record.evicted {
                let akey = archive_key(&self.record.id, report.attempt.number);
                let payload = serde_json::to_string(&ArchivedReport {
                    version: ARCHIVE_VERSION,
                    id: self.record.id.clone(),
                    report: report.clone(),
                })
                .map_err(|e| e.to_string())?;
                archive_entries.push((akey, payload));
            }
            let prefix = archive_prefix(&self.record.id);
            db.compare_exchange_kv_with_archive(
                key,
                self.saved.clone(),
                next.clone(),
                archive_entries,
                Some((prefix, ARCHIVE_LIMIT)),
            )
            .await
            .map_err(|e| e.to_string())?
        };
        if !swapped {
            return Err("schedule ledger changed during execution".into());
        }
        self.record.evicted.clear();
        self.saved = Some(next);
        Ok(())
    }
}

#[cfg(test)]
pub(super) async fn recover(db: &PersistenceHandle) -> Result<(), String> {
    recover_with_config(db, &crate::SharedConfig::default()).await
}

pub(super) async fn recover_with_config(
    db: &PersistenceHandle,
    config: &crate::SharedConfig,
) -> Result<(), String> {
    let rows = read_store(db, |r| r.kv_with_prefix(PREFIX).map_err(|e| e.to_string())).await?;
    for (key, raw) in rows {
        let record = match Record::parse(&key, &raw) {
            Ok(row) => row,
            Err(error) => {
                tracing::error!(%error, "ignoring damaged schedule ledger");
                continue;
            }
        };
        if record.running() {
            let mut cursor = Cursor {
                record,
                saved: Some(raw),
            };
            if cursor.record.suspended() {
                let cfg = config.read().await;
                if !cursor.record.expire_wait(Timestamp::now(), &cfg)? {
                    continue;
                }
            } else {
                cursor.record.interrupt_all(
                    Timestamp::now(),
                    "Daemon stopped before recording the outcome",
                )?;
            }
            cursor.commit(db).await?;
        }
    }
    Ok(())
}
