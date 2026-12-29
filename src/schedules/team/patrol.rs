//! Recurrence is a sequence of bounded team runs. Keep a checkpoint from
//! before the current cycle so replay always sees the original evidence,
//! ranking and remaining budgets, including while the team is dormant.
#[path = "agenda.rs"]
mod agenda;
#[path = "evolution.rs"]
mod evolution;
#[path = "learning.rs"]
pub(super) mod learning;
use super::Decisions;
use super::{
    Board, State, Turn,
    board::sources::Totals as SourceTotals,
    exploration::Receipt,
    fallback::Fallback,
    governance::{Boundary, Organization, Review},
    knowledge::{Dispute, Fact, MAX_FACTS},
    planning::{Decision, Quality},
};
use crate::schedules::{
    goals::validate_report,
    ledger::{HISTORY, Reason, Record, Update},
    tracking::Finding,
};
use jiff::Timestamp;
use learning::{Feedback, Learning};
use nuo_persistence::config::{Patrol, Team};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, VecDeque};

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Usage {
    pub requests: u64,
    pub tokens: u64,
    pub cost_nano_usd: u64,
    pub incomplete: bool,
}

impl Usage {
    fn plus(self, other: Self) -> Self {
        Self {
            requests: self.requests.saturating_add(other.requests),
            tokens: self.tokens.saturating_add(other.tokens),
            cost_nano_usd: self.cost_nano_usd.saturating_add(other.cost_nano_usd),
            incomplete: self.incomplete || other.incomplete,
        }
    }

    fn for_turns(turns: &[Turn]) -> Self {
        turns
            .iter()
            .filter_map(|t| t.settled.as_ref()?.usage)
            .fold(Self::default(), Self::plus)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Cycle {
    number: u64,
    due: Timestamp,
    first_attempt: u64,
    last_attempt: u64,
    finished: Timestamp,
    reason: Reason,
    report: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    fallback: Option<Fallback>,
    usage: Usage,
    changed: Vec<String>,
    alert_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sources: Option<SourceTotals>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    planning: Option<Decision>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    governance: Option<Boundary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    exploration: Option<Receipt>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    feedback: Feedback,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    agenda: Option<agenda::Round>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    evolution: Option<evolution::Audit>,
}

impl Cycle {
    fn fallback_view(&self) -> Value {
        Fallback::view(self.fallback.as_ref(), self.last_attempt, self.finished)
    }

    // A fixed patrol stays on its original grid. An adaptive patrol waits
    // the chosen delay after settlement, including after a late wakeup.
    fn next_slot(&self, row: &Record, patrol: Patrol) -> Result<Option<Timestamp>, String> {
        match (patrol.planning, &self.planning) {
            (Some(policy), Some(decision)) => {
                let seconds = decision.interval(
                    policy,
                    row.every_secs.ok_or("missing patrol base interval")?,
                );
                Timestamp::new(
                    self.finished.as_second() + i64::from(seconds),
                    self.finished.subsec_nanosecond(),
                )
                .map(Some)
                .map_err(|e| e.to_string())
            }
            (None, None) => row.following(row.latest_slot(self.due, self.finished)?),
            _ => Err("inconsistent patrol planning mode".into()),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Archive {
    // A ledger created before stable citations must replay its current
    // cycle with the original selector until the next durable rollover.
    #[serde(default)]
    pub stable_citations: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    investments: Vec<agenda::Charge>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    revisions: Vec<evolution::Change>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    learning: Option<Learning>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub organization: Option<Organization>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    lifetime_quality: BTreeMap<String, Quality>,
    pub due: Timestamp,
    pub survey_start: usize,
    usage: Usage,
    cycles: VecDeque<Cycle>,
    latest_change_sha256: Option<String>,
    pub knowledge: BTreeMap<String, Fact>,
    pub disputes: BTreeMap<String, Dispute>,
    pub domain_scores: BTreeMap<String, u32>,
}

fn fingerprint(update: &Update) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(Sha256::digest(json!(update).to_string()))
}

impl Archive {
    pub fn new(due: Timestamp, policy: &Team) -> Self {
        Self {
            stable_citations: true,
            investments: Vec::new(),
            revisions: Vec::new(),
            learning: learning::enabled(policy).then(Learning::default),
            organization: Organization::initial(policy),
            lifetime_quality: BTreeMap::new(),
            due,
            survey_start: 0,
            usage: Usage::default(),
            cycles: VecDeque::new(),
            latest_change_sha256: None,
            knowledge: BTreeMap::new(),
            disputes: BTreeMap::new(),
            domain_scores: BTreeMap::new(),
        }
    }

    pub(super) fn last_decision(&self) -> Option<&Decision> {
        self.cycles.front()?.planning.as_ref()
    }

    pub(super) fn decisions(&self) -> impl Iterator<Item = &Decision> {
        self.cycles.iter().filter_map(|c| c.planning.as_ref())
    }

    pub(super) fn review<'a>(
        &'a self,
        row: &'a Record,
        state: &'a State,
        org: &'a Organization,
    ) -> Result<Review<'a>, String> {
        let cycle = self.cycles.front().ok_or("missing closed cycle")?;
        Ok(Review {
            row,
            state,
            org,
            feedback: &cycle.feedback,
            decision: cycle.planning.as_ref().ok_or("missing planning decision")?,
            attempt: cycle.last_attempt,
            finished: cycle.finished,
        })
    }

    pub(super) fn expeditions(&self) -> impl Iterator<Item = (usize, &Receipt)> {
        self.cycles
            .iter()
            .enumerate()
            .filter_map(|(i, c)| Some((i, c.exploration.as_ref()?)))
    }

    pub(super) fn publishable(&self) -> impl Iterator<Item = (u64, &Receipt)> {
        self.cycles
            .iter()
            .filter(|c| c.reason == Reason::Completed)
            .filter_map(|c| Some((c.last_attempt, c.exploration.as_ref()?)))
    }

    // Owner previews and the actual first claim must project the same roster
    // and feedback before evaluating a strategy change or its agenda.
    fn seal_owner(
        &mut self,
        row: &Record,
        state: &State,
        decisions: &Decisions,
        now: Timestamp,
    ) -> Result<(), String> {
        self.apply_ratings(row, state, &decisions.ratings);
        self.project_verdicts(&decisions.verdicts);
        if let Some(org) = &self.organization {
            let sealed = self.review(row, state, org)?.seal(&decisions.roster, now)?;
            if org.active() != sealed.next.active() {
                self.survey_start = 0;
            }
            self.cycles
                .front_mut()
                .ok_or("missing governance cycle")?
                .governance = Some(sealed.audit);
            self.organization = Some(sealed.next);
        }
        Ok(())
    }

    fn attempts(&self) -> u64 {
        self.cycles.front().map_or(0, |c| c.last_attempt)
    }
    pub(super) fn count(&self) -> u64 {
        self.cycles.front().map_or(0, |c| c.number)
    }

    fn validate(&self, state: &State, patrol: Patrol, row: &Record) -> Result<(), String> {
        let registered = state.registered_domains();
        let mut org = self.organization.as_ref();
        if self.survey_start >= state.scouts().len()
            || org.is_some() != state.policy.governance.is_some()
            || self.learning.is_some() != learning::enabled(&state.policy)
            || self
                .learning
                .as_ref()
                .is_some_and(|l| !l.valid(self, &state.policy))
            || org.is_some_and(|o| !o.valid(&state.policy))
            || (org.is_none() && !self.lifetime_quality.is_empty())
            || self
                .lifetime_quality
                .keys()
                .any(|d| !registered.contains(d))
            || self.cycles.len() > HISTORY
            || !self.valid_evolution(state, row)
            || !self.valid_agenda(state)
            || !self.valid_strategy(state)
            || !self.valid_knowledge(&registered)
            || (self.cycles.is_empty()
                && (!self.knowledge.is_empty()
                    || !self.disputes.is_empty()
                    || !self.domain_scores.is_empty()
                    || self.survey_start != 0))
            || self.attempts() >= u64::from(state.max_runs)
            || self.count().min(HISTORY as u64) != self.cycles.len() as u64
        {
            return Err("invalid patrol checkpoint".into());
        }
        let mut due = self.due;
        let mut number = self.count();
        let mut last = self.attempts();
        let mut recent = Usage::default();
        let mut quality = BTreeMap::new();
        for (index, c) in self.cycles.iter().enumerate() {
            // Validate each archived decision against the roster that
            // actually performed that cycle, then walk the transition back.
            match (&c.governance, org) {
                (Some(boundary), Some(after)) if boundary.before.valid(&state.policy) => {
                    let decision = c.planning.as_ref().ok_or("missing governed decision")?;
                    let review = Review {
                        row,
                        state,
                        org: &boundary.before,
                        decision,
                        feedback: &c.feedback,
                        attempt: c.last_attempt,
                        finished: c.finished,
                    };
                    if boundary.at < due
                        || (index == 0
                            && state.turns.first().map(|t| t.started) != Some(boundary.at))
                    {
                        return Err("invalid roster transition time".into());
                    }
                    boundary.verify(&review, after)?;
                    decision.accumulate(&mut quality);
                    org = Some(&boundary.before);
                }
                (None, None) if !c.planning.as_ref().is_some_and(Decision::has_auto_support) => {}
                _ => return Err("missing or invalid roster history".into()),
            }
            let domains: Vec<String> = org
                .map_or(state.policy.scouts.as_slice(), Organization::active)
                .iter()
                .map(|s| s.domain.clone())
                .collect();
            if number == 0
                || c.number != number
                || !c.valid_feedback(self, index == 0)
                || c.first_attempt == 0
                || c.last_attempt != last
                || c.first_attempt > last
                || last - c.first_attempt >= u64::from(patrol.runs_per_cycle)
                || c.next_slot(row, patrol)? != Some(due)
                || (c.number == 1 && row.at.is_some_and(|at| c.due != at))
                || (c.reason == Reason::CycleCostLimit)
                    != patrol
                        .cycle_budget_nano_usd
                        .is_some_and(|n| c.usage.cost_nano_usd >= n)
                || (c.reason == Reason::Completed && c.report.is_none())
                || (c.reason == Reason::ReportFailed && c.report.is_some())
                || c.fallback.as_ref().is_some_and(|summary| {
                    c.reason != Reason::ReportFailed
                        || !summary.valid(last, c.finished, domains.len())
                })
                || (c.reason != Reason::CycleCostLimit
                    && last - c.first_attempt < domains.len() as u64)
                || c.sources.as_ref().is_some_and(|totals| {
                    last - c.first_attempt + 1 < domains.len() as u64
                        || !totals.valid(domains.len())
                })
                || c.exploration.as_ref().is_some_and(|r| {
                    r.verified_key().is_some_and(|k| {
                        c.planning
                            .as_ref()
                            .is_none_or(|p| !p.reviewed_successfully(k))
                    }) || !r.valid(
                        &state.policy,
                        &domains,
                        &c.changed,
                        last - c.first_attempt + 1,
                        c.due,
                        c.finished,
                    )
                })
                || c.changed.len() > MAX_FACTS
                || c.changed.iter().any(|key| !Finding::valid_key(key))
                || c.changed.windows(2).any(|w| w[0] >= w[1])
                || c.report
                    .as_ref()
                    .is_some_and(|s| validate_report(s).is_err())
                || !matches!(
                    c.reason,
                    Reason::Completed | Reason::ReportFailed | Reason::CycleCostLimit
                )
            {
                return Err("invalid prior patrol cycle".into());
            }
            if let Some(decision) = &c.planning {
                let previous = self.cycles.get(index + 1).and_then(|c| c.planning.as_ref());
                decision.validate(
                    &domains,
                    c.reason,
                    &c.changed,
                    previous,
                    previous.is_none() && c.number > 1,
                    (last - c.first_attempt + 1) as usize,
                )?;
                if index == 0 {
                    decision.validate_evidence(self)?;
                }
            }
            due = c.due;
            last = c.first_attempt - 1;
            number -= 1;
            recent = recent.plus(c.usage);
        }
        if (number == 0
            && (org != Organization::initial(&state.policy).as_ref()
                || self.lifetime_quality != quality))
            || quality
                .keys()
                .any(|d| !self.lifetime_quality.contains_key(d))
            || self.lifetime_quality.iter().any(|(d, total)| {
                let recent = quality.get(d).copied().unwrap_or_default();
                !total.includes(&recent, number)
            })
        {
            return Err("invalid initial roster or quality counters".into());
        }
        if (number == 0 && (last != 0 || self.usage != recent))
            || (number != 0
                && (last < number
                    || last > number.saturating_mul(u64::from(patrol.runs_per_cycle))))
            || (recent.incomplete && !self.usage.incomplete)
            || recent.requests > self.usage.requests
            || recent.tokens > self.usage.tokens
            || recent.cost_nano_usd > self.usage.cost_nano_usd
            || (state.metered_limit() && self.usage.incomplete)
            || patrol
                .total_budget_nano_usd
                .is_some_and(|v| self.usage.cost_nano_usd >= v)
        {
            return Err("invalid cumulative patrol totals".into());
        }
        if row
            .latest_change
            .as_ref()
            .is_none_or(|u| u.attempt <= self.attempts())
            && row.latest_change.as_ref().map(fingerprint) != self.latest_change_sha256
        {
            return Err("invalid archived patrol change".into());
        }
        let previous = self
            .cycles
            .iter()
            .take(HISTORY - usize::from(state.completion().is_some()))
            .filter_map(|c| c.alert_sha256.as_ref());
        if !row
            .alerts
            .iter()
            .filter(|a| a.attempt <= self.attempts())
            .map(fingerprint)
            .eq(previous.cloned())
        {
            return Err("invalid archived patrol alerts".into());
        }
        Ok(())
    }
}

impl State {
    pub(super) fn offset(&self) -> u64 {
        self.archive.as_ref().map_or(0, Archive::attempts)
    }
    pub(super) fn cycle_limit(&self) -> usize {
        let remaining = u64::from(self.max_runs).saturating_sub(self.offset());
        let limit = self
            .policy
            .patrol
            .map_or(self.max_runs, |p| p.runs_per_cycle);
        remaining.min(u64::from(limit)) as usize
    }

    pub(super) fn usage(&self, turns: &[Turn]) -> Usage {
        self.archive
            .as_ref()
            .map_or(Usage::default(), |a| a.usage)
            .plus(Usage::for_turns(turns))
    }

    pub(super) fn metered_limit(&self) -> bool {
        self.policy
            .patrol
            .is_some_and(|p| p.cycle_budget_nano_usd.is_some() || p.total_budget_nano_usd.is_some())
    }

    pub(super) fn remaining_spend(&self) -> Option<u64> {
        let p = self.policy.patrol?;
        p.cycle_budget_nano_usd
            .map(|budget| budget.saturating_sub(Usage::for_turns(&self.turns).cost_nano_usd))
            .into_iter()
            .chain(
                p.total_budget_nano_usd
                    .map(|budget| budget.saturating_sub(self.usage(&self.turns).cost_nano_usd)),
            )
            .min()
    }

    pub(super) fn cost_stop(&self, turns: &[Turn]) -> Option<Reason> {
        let policy = self.policy.patrol?;
        if !self.metered_limit() {
            return None;
        }
        let total = self.usage(turns);
        if total.incomplete {
            return Some(Reason::CostUnknown);
        }
        if policy
            .total_budget_nano_usd
            .is_some_and(|n| total.cost_nano_usd >= n)
        {
            return Some(Reason::TotalCostLimit);
        }
        if policy
            .cycle_budget_nano_usd
            .is_some_and(|n| Usage::for_turns(turns).cost_nano_usd >= n)
        {
            return Some(Reason::CycleCostLimit);
        }
        None
    }

    pub(super) fn board(&self, turns: &[Turn]) -> Board {
        let mut board = Board::from_turns(turns);
        if let (Some(archive), Some(p), Some(first)) =
            (&self.archive, self.policy.patrol, turns.first())
        {
            // A later survey may run after a long pause. Age evidence as
            // of the last completed observation, stable on prefix replay.
            let cutoff = if p.planning.is_some() {
                turns
                    .iter()
                    .filter(|t| !matches!(t.work, super::Work::Synthesize))
                    .filter_map(|t| t.settled.as_ref().map(|done| done.finished))
                    .max()
                    .unwrap_or(first.started)
            } else {
                first.started
            };
            board.apply_history(archive, p, cutoff);
        }
        board
    }

    // Fold the current log once at the boundary. Keeping the checkpoint
    // immutable during a cycle avoids using new evidence to justify old work.
    pub(super) fn closed(&self) -> Option<(Archive, Vec<Finding>)> {
        let reason = self.completion()?;
        let mut archive = self.archive.clone()?;
        let finished = self.turns.last()?.settled.as_ref()?.finished;
        // A financial stop can cut short the initial wave. Publish no
        // partial survey evidence before the other domains had their turn.
        let board = self.board(&self.turns);
        let changes = if self.turns.len() >= self.scouts().len() {
            archive.update(&board, self.turns.first()?.started)
        } else {
            archive.quarantine(&board, self.turns.first()?.started);
            archive.survey_start = (archive.survey_start + self.turns.len()) % self.scouts().len();
            Vec::new()
        };
        let delta = Board::bounded(changes.iter().collect());
        let last_attempt = self.offset() + self.turns.len() as u64;
        let (change, alert) = Update {
            attempt: last_attempt,
            at: finished,
            findings: delta.clone(),
        }
        .split(self.notify, true);
        if let Some(change) = change {
            archive.latest_change_sha256 = Some(fingerprint(&change));
        }
        let usage = Usage::for_turns(&self.turns);
        let exploration = self.expedition(&board);
        let number = archive.count() + 1;
        if let Some(learning) = &mut archive.learning {
            learning.observe(&board, self.archive.as_ref()?, number, exploration.as_ref());
        }
        archive.charge(self, exploration.as_ref());
        let cycle = Cycle {
            agenda: archive.propose(self, &board, &changes, reason, finished),
            evolution: archive.assess_revision(self, &board, reason, finished),
            feedback: archive.continued_feedback(&board),
            exploration,
            sources: (self.turns.len() >= self.scouts().len())
                .then(|| SourceTotals::from_board(&board)),
            governance: None,
            planning: self
                .planning_enabled()
                .then(|| Decision::derive(self, &board, &archive, &changes, reason)),
            number,
            due: archive.due,
            alert_sha256: alert.as_ref().map(fingerprint),
            first_attempt: self.offset() + 1,
            last_attempt,
            finished,
            reason,
            report: self.report().map(str::to_owned),
            fallback: (reason == Reason::ReportFailed).then(|| {
                Fallback::capture(
                    &board,
                    self.policy.patrol.map(|p| (&archive, p.recheck_after_secs)),
                    last_attempt,
                    finished,
                )
            }),
            usage,
            changed: changes.iter().map(|f| f.key.clone()).collect(),
        };
        if archive.organization.is_some()
            && let Some(decision) = &cycle.planning
        {
            decision.accumulate(&mut archive.lifetime_quality);
        }
        archive.usage = archive.usage.plus(usage);
        archive.cycles.push_front(cycle);
        archive.cycles.truncate(HISTORY);
        archive.record_review(self, finished);
        Some((archive, delta))
    }

    /// Re-evaluate eligibility when a late subscriber reads the last
    /// committed delta. Keep the owner's historical receipt intact.
    pub(in crate::schedules) fn filter_change(&self, update: &mut Update, now: Timestamp) {
        let (Some(base), Some(policy)) = (&self.archive, self.policy.patrol) else {
            return;
        };
        let closed = self.closed();
        let archive = closed.as_ref().map_or(base, |(a, _)| a);
        // A committed challenge immediately withholds the old finding.
        // A replacement or reinstatement still requires a closed cycle.
        let in_progress = closed.is_none().then(|| self.board(&self.turns));
        update.findings.retain(|item| {
            if archive.challenged(&item.key)
                || in_progress
                    .as_ref()
                    .and_then(|board| board.subjects.get(&item.key))
                    .is_some_and(super::board::Subject::disputed)
            {
                return false;
            }
            archive
                .knowledge
                .get(&item.key)
                .is_some_and(|f| f.current == *item && !f.expired(now, policy.recheck_after_secs))
        });
    }

    pub(super) fn digest(&self) -> Vec<Finding> {
        self.closed()
            .map_or_else(|| self.board(&self.turns).digest(), |(_, delta)| delta)
    }

    fn another_survey_fits(&self) -> bool {
        let spent = self.offset() + self.turns.len() as u64;
        u64::from(self.max_runs).saturating_sub(spent) > self.scouts().len() as u64
    }

    pub(super) fn deadline(&self, row: &Record) -> Result<Option<Timestamp>, String> {
        let Some(archive) = &self.archive else {
            return Ok(None);
        };
        let Some(reason) = self.completion() else {
            return Ok(Some(archive.due));
        };
        if matches!(reason, Reason::TotalCostLimit | Reason::CostUnknown)
            || !self.another_survey_fits()
        {
            return Ok(None);
        }
        let (closed, _) = self.closed().ok_or("missing patrol settlement")?;
        closed
            .cycles
            .front()
            .ok_or("missing patrol summary")?
            .next_slot(row, self.policy.patrol.ok_or("missing patrol policy")?)
    }

    pub(super) fn roll(
        &self,
        due: Timestamp,
        row: &Record,
        decisions: &Decisions,
        now: Timestamp,
    ) -> Result<Archive, String> {
        let (mut archive, _) = self.closed().ok_or("patrol cycle is not settled")?;
        archive.seal_owner(row, self, decisions, now)?;
        archive.seal_revision(row, self, &decisions.strategy, now)?;
        archive.seal_agenda(row, self, &decisions.agenda, now);
        archive.stable_citations = true;
        archive.due = due;
        Ok(archive)
    }

    fn previous_cycle(&self, attempt: u64) -> Option<&Cycle> {
        self.archive
            .as_ref()?
            .cycles
            .iter()
            .take(HISTORY - usize::from(self.completion().is_some()))
            .find(|c| c.last_attempt == attempt)
    }

    pub(in crate::schedules) fn previous_completion(
        &self,
        attempt: u64,
    ) -> Option<(Reason, Option<&str>)> {
        let cycle = self.previous_cycle(attempt)?;
        Some((cycle.reason, cycle.report.as_deref()))
    }

    pub(in crate::schedules) fn fallback_view(&self, attempt: u64) -> Option<Value> {
        if let Some(cycle) = self.previous_cycle(attempt) {
            return (cycle.reason == Reason::ReportFailed).then(|| cycle.fallback_view());
        }
        if self.completion() != Some(Reason::ReportFailed)
            || attempt != self.offset() + self.turns.len() as u64
        {
            return None;
        }
        if self.archive.is_some() {
            return Some(self.closed()?.0.cycles.front()?.fallback_view());
        }
        let finished = self.turns.last()?.settled.as_ref()?.finished;
        let snapshot = Fallback::capture(&self.board(&self.turns), None, attempt, finished);
        Some(Fallback::view(Some(&snapshot), attempt, finished))
    }

    pub(super) fn validate_patrol(&self, row: &Record) -> Result<(), String> {
        self.policy.validate_clock(row.every_secs)?;
        match (&self.archive, self.policy.patrol) {
            (Some(archive), Some(policy)) => {
                archive.validate(self, policy, row)?;
                if self.cycle_limit() <= self.scouts().len()
                    || (archive.count() == 0 && row.at.is_some_and(|at| at != archive.due))
                    || row.next_due != self.deadline(row)?
                {
                    return Err("invalid patrol deadline or budget".into());
                }
            }
            (None, None)
                if (row.at.is_none() || row.next_due.is_none() || row.at == row.next_due)
                    && self.completion().is_some() == row.next_due.is_none() => {}
            _ => return Err("inconsistent team recurrence".into()),
        }
        Ok(())
    }

    pub(super) fn project_patrol(&self, item: &mut Value, detail: bool, every_secs: Option<u32>) {
        let Some(base) = &self.archive else { return };
        let closed = self.closed();
        let archive = closed.as_ref().map_or(base, |(a, _)| a);
        item["remembered"] = json!(archive.knowledge.len());
        let team = &mut item["team"];
        team["cycles_completed"] = json!(archive.count());
        team["usage"] = json!(self.usage(&self.turns));
        team["cycle_usage"] = json!(Usage::for_turns(&self.turns));
        team["cycle_remaining"] = json!(self.cycle_limit() - self.turns.len());
        if let Some(org) = &archive.organization {
            team["governance"] = org.view();
            if detail {
                team["governance"]["lifetime_quality"] = json!(archive.lifetime_quality);
            }
        }
        if detail {
            if let (Some(policy), Some(base)) =
                (self.policy.patrol.and_then(|p| p.planning), every_secs)
            {
                team["planning"] = archive.planning_view(policy, base);
            }
            let ttl = self.policy.patrol.map_or(0, |p| p.recheck_after_secs);
            let now = Timestamp::now();
            if self.policy.agenda.is_some() {
                team["agenda"] = archive.agenda_view(self, now);
                if let Some(policy) = &self.policy.strategy {
                    team["strategy"] = archive.strategy_view(self, policy, now);
                }
            }
            if let Some(stats) = archive.learning_view(now, ttl) {
                team["learning"] = stats;
            }
            if self.policy.exploration.is_some() {
                team["exploration"] = archive.exploration_view(self, now);
            }
            team["cycles"] = json!(archive.cycles);
            for (summary, cycle) in team["cycles"]
                .as_array_mut()
                .into_iter()
                .flatten()
                .zip(&archive.cycles)
            {
                if let Some(obj) = summary.as_object_mut() {
                    obj.remove("alert_sha256");
                    if cycle.reason == Reason::ReportFailed {
                        obj.insert("fallback".to_owned(), cycle.fallback_view());
                    }
                }
            }
            team["knowledge"] = json!(archive.knowledge);
            team["disputes"] = json!(archive.disputes);
            team["domain_scores"] = json!(archive.domain_scores);
            for (key, fact) in &archive.knowledge {
                team["knowledge"][key]["expired"] =
                    json!(fact.expired(now, ttl) || archive.challenged(key));
            }
        }
    }
}
