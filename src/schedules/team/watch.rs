//! Only a settled survey can supply a baseline. A later comparison can
//! defer the next wave, never refresh evidence or cast a vote for it.
use super::{Decisions, Dispatch, Reason, Record, Reply, State, Work, exploration};
use crate::schedules::{
    Worker,
    ledger::{Cursor, Outcome},
};
use futures::future::join_all;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;

type Pages = BTreeMap<String, String>;

pub(super) struct Scan(pub(super) Option<Pages>);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Status {
    #[default]
    Waiting,
    Baseline,
    Checking,
    Changed,
    Unavailable,
    Interrupted,
    WorkDue,
    Refresh,
    Deferred,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Checkpoint {
    status: Status,
    at: Option<Timestamp>,
    pages: Pages,
    checks: u64,
    consecutive: u32,
    deferred: u64,
    until: Option<Timestamp>,
}

impl Checkpoint {
    pub(super) fn permits_claim(&self) -> bool {
        !matches!(
            self.status,
            Status::Waiting | Status::Checking | Status::Deferred
        )
    }

    pub(super) fn view(&self) -> Value {
        json!({"status":self.status,"at":self.at,"observed_pages":self.pages.len(),
            "checks":self.checks, "consecutive_deferrals":self.consecutive,
            "total_deferrals":self.deferred,"deferred_until":self.until})
    }

    fn survey(&mut self, status: Status, now: Timestamp) {
        self.status = status;
        self.at = Some(now);
        self.consecutive = 0;
        self.until = None;
        self.pages.clear();
    }
}

impl State {
    pub(in crate::schedules) fn deferred_until(&self) -> Option<Timestamp> {
        self.watch.as_ref()?.until
    }

    // Store only the digest observed by the host in this very survey. The
    // model's citation, memory and a separate fetch cannot supply a baseline.
    pub(super) fn record_page(&mut self, index: usize, digest: String) {
        if let Some(watch) = &mut self.watch
            && let Some(turn) = self.turns.get(index)
            && let Work::Survey { domain } = &turn.work
            && turn
                .settled
                .as_ref()
                .is_some_and(|s| s.outcome == Outcome::Succeeded)
            && exploration::valid_digest(&digest)
        {
            watch.pages.insert(domain.clone(), digest);
        }
    }

    pub(super) fn validate_watch(&self, row: &Record) -> Result<(), String> {
        let (watch, policy) = match (&self.watch, &self.policy.watch) {
            (None, None) => return Ok(()),
            (Some(w), Some(p)) => (w, p),
            _ => return Err("inconsistent source watch policy".into()),
        };
        let prior = self
            .archive
            .as_ref()
            .ok_or("missing watch archive")?
            .count();
        // A comparison either deferred this wave or led to the first claim
        // of a new one. Only a reserved check can still be undecided.
        let pending = u64::from(watch.status == Status::Checking);
        let consecutive = u64::from(watch.consecutive);
        let Some(full_checks) = watch.checks.checked_sub(watch.deferred) else {
            return Err("missing source checks".into());
        };
        let valid_phase = match watch.status {
            Status::Waiting => row.attempts == 0 && watch.at.is_none() && watch.checks == 0,
            Status::Checking | Status::Deferred => {
                let at = watch.at.ok_or("missing source check time")?;
                let next = next_check(row, at)?;
                row.next_due.is_some_and(|due| at >= due)
                    && self.ready_to_wait(row, &Decisions::default(), at, next)
                    && if watch.status == Status::Deferred {
                        watch.consecutive > 0 && watch.until == Some(next)
                    } else {
                        watch.consecutive < policy.max_deferrals
                    }
            }
            phase => {
                row.attempts > 0
                    && watch.at.is_some()
                    && watch.consecutive == 0
                    && (phase == Status::Baseline) == (prior == 0)
                    && match phase {
                        Status::Changed | Status::Interrupted => full_checks > 0,
                        Status::Refresh => watch.deferred >= u64::from(policy.max_deferrals),
                        _ => true,
                    }
            }
        };
        if !valid_phase
            || (watch.status == Status::Deferred) != watch.until.is_some()
            || watch.consecutive > policy.max_deferrals
            || !(consecutive..=consecutive + prior * u64::from(policy.max_deferrals))
                .contains(&watch.deferred)
            || !(pending..=pending + prior).contains(&full_checks)
            || watch.pages.iter().any(|(domain, digest)| {
                !exploration::valid_digest(digest)
                    || !self.turns.iter().any(|t| {
                        matches!(&t.work, Work::Survey {domain:d} if d == domain)
                            && t.settled
                                .as_ref()
                                .is_some_and(|s| s.outcome == Outcome::Succeeded)
                    })
            })
        {
            return Err("invalid source watch checkpoint".into());
        }
        Ok(())
    }

    fn ready_to_wait(
        &self,
        row: &Record,
        owner: &Decisions,
        now: Timestamp,
        until: Timestamp,
    ) -> bool {
        let (Some(policy), Some(patrol), Some(watch)) =
            (&self.policy.watch, self.policy.patrol, &self.watch)
        else {
            return false;
        };
        if self.completion() != Some(Reason::Completed)
            || watch.pages.len() != policy.sources.len()
            || !self.turns.iter().all(|turn| {
                match (
                    &turn.work,
                    turn.settled.as_ref().and_then(|s| s.reply.as_ref()),
                ) {
                    (Work::Survey { domain }, Some(Reply::Survey { findings, leads })) => {
                        leads.is_empty()
                            && !findings.is_empty()
                            && policy.sources.iter().any(|source| {
                                source.domain == *domain
                                    && findings.iter().all(|f| f.url == source.url)
                            })
                    }
                    (
                        Work::Synthesize,
                        Some(Reply::Report {
                            proposals,
                            agenda,
                            revision,
                            ..
                        }),
                    ) => proposals.is_empty() && agenda.is_empty() && revision.is_none(),
                    // A follow-up, review or probe may depend on other pages.
                    _ => false,
                }
            })
        {
            return false;
        }
        let board = self.board(&self.turns);
        if !board.pending().is_empty() || board.subjects.values().any(|s| s.accepted().is_none()) {
            return false;
        }
        let Some((mut archive, _)) = self.closed() else {
            return false;
        };
        archive.apply_ratings(row, self, &owner.ratings);
        archive.disputes.is_empty()
            && !archive.has_open_questions(self, now)
            && archive.knowledge.iter().all(|(key, f)| {
                f.verified_at <= now
                    && !archive.challenged(key)
                    && !f.expired(until, patrol.recheck_after_secs)
                    && policy.sources.iter().any(|s| s.url == f.current.url)
            })
    }
}

// Keep the originally booked slot for replay and use the next base interval
// for checks. A late wakeup never produces a burst of catch-up surveys.
fn next_check(row: &Record, now: Timestamp) -> Result<Timestamp, String> {
    let due = row.next_due.ok_or("missing source check deadline")?;
    row.following(row.latest_slot(due, now)?)?
        .ok_or_else(|| "missing source check clock".into())
}

impl Record {
    /// Persist Checking before I/O. On recovery bypass a lost check and
    /// atomically start a fresh wave rather than replaying its Web requests.
    pub(super) fn start_scan(&mut self, now: Timestamp) -> Result<bool, String> {
        let state = self.team.as_ref().ok_or("missing team")?;
        let Some(watch) = &state.watch else {
            return Ok(false);
        };
        if !state.turns.is_empty() && state.completion().is_none() {
            return Ok(false);
        }
        let policy = state.policy.watch.as_ref().ok_or("missing source policy")?;
        if watch.until.or(self.next_due).is_none_or(|due| now < due) {
            return Err("source check is not due".into());
        }
        let status = if watch.status == Status::Checking {
            Status::Interrupted
        } else if state.turns.is_empty() {
            Status::Baseline
        } else if watch.consecutive >= policy.max_deferrals {
            Status::Refresh
        } else if watch.pages.len() != policy.sources.len() {
            Status::Unavailable
        } else if !state.ready_to_wait(self, &Decisions::default(), now, next_check(self, now)?) {
            Status::WorkDue
        } else {
            Status::Checking
        };
        let watch = self
            .team
            .as_mut()
            .and_then(|s| s.watch.as_mut())
            .ok_or("missing source watch")?;
        if status == Status::Checking {
            watch.status = status;
            watch.at = Some(now);
            watch.until = None;
            watch.checks += 1;
            Ok(true)
        } else {
            watch.survey(status, now);
            Ok(false)
        }
    }

    pub(super) fn finish_scan(
        &mut self,
        Scan(result): Scan,
        owner: &Decisions,
        now: Timestamp,
    ) -> Result<bool, String> {
        let state = self.team.as_ref().ok_or("missing team")?;
        let watch = state.watch.as_ref().ok_or("missing watch checkpoint")?;
        if watch.status != Status::Checking {
            return Err("unreserved source check".into());
        }
        let until = next_check(self, now)?;
        let status = match result {
            None => Status::Unavailable,
            Some(pages) if pages != watch.pages => Status::Changed,
            Some(_) if !state.ready_to_wait(self, owner, now, until) => Status::WorkDue,
            Some(_) => Status::Deferred,
        };
        let watch = self
            .team
            .as_mut()
            .and_then(|s| s.watch.as_mut())
            .ok_or("missing source watch")?;
        if status == Status::Deferred {
            watch.status = status;
            watch.at = Some(now);
            watch.consecutive += 1;
            watch.deferred += 1;
            watch.until = Some(until);
            Ok(true)
        } else {
            watch.survey(status, now);
            Ok(false)
        }
    }
}

impl Worker {
    pub(super) async fn scan_sources(&self, cursor: &mut Cursor) -> Result<Option<Scan>, String> {
        if self.plan.team.as_ref().is_none_or(|t| t.watch.is_none()) {
            return Ok(None);
        }
        if !self.current().await {
            self.stop.cancel();
            return Ok(None);
        }
        if !cursor.record.start_scan(Timestamp::now())? {
            return Ok(None);
        }
        cursor.commit(&self.db).await?;
        let team = self.plan.team.as_ref().ok_or("missing team")?;
        let policy = team.watch.as_ref().ok_or("missing source policy")?;
        let reads = policy.sources.iter().map(|source| async move {
            let mut dispatch = Dispatch::new(&self.plan);
            dispatch.role = team
                .scouts
                .iter()
                .find(|s| s.domain == source.domain)?
                .role
                .clone();
            dispatch.watch_url = Some(source.url.clone());
            let _permit = tokio::select! {
                biased;
                _ = self.stop.cancelled() => return None,
                permit = self.slots.acquire() => permit.ok()?,
            };
            let (outcome, digest) = self.execute_claim(dispatch).await;
            (outcome == Outcome::Succeeded && exploration::valid_digest(&digest))
                .then(|| (source.domain.clone(), digest))
        });
        Ok(Some(Scan(join_all(reads).await.into_iter().collect())))
    }
}
