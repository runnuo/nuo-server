//! One owner-approved edit at a cycle boundary. The configured strategy
//! remains immutable. A bounded log, independent of the rolling patrol
//! window, determines which milestones existed when a claim was made.
#[path = "evaluation.rs"]
mod evaluation;
use super::super::{
    Decisions, Reply,
    exploration::{Seed, digest},
    proposals::Revision,
};
use super::{Archive, Board, Cycle, Reason, Record, State};
use crate::schedules::signals::{Rating, StrategyAction, StrategyVotes, Verdict, Verdicts};
use evaluation::{Evaluation, Standing};
use jiff::Timestamp;
use nuo_persistence::config::{Evolution, Milestone, Strategy, Team};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{borrow::Cow, collections::BTreeSet};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Proof {
    anchors: [Seed; 2],
    domains: [String; 2],
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Outcome {
    Proposed,
    Dismissed,
    Applied,
    Rejected,
    Expired,
    Blocked,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Block {
    Scope,
    Evidence,
    Feedback,
    Budget,
    Domain,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Offer {
    proposal: Revision,
    proof: Option<Proof>,
    status: Outcome,
    #[serde(skip_serializing_if = "Option::is_none")]
    blocked_by: Option<Block>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Audit {
    fingerprint: String,
    offer: Option<Offer>,
    // Owner assessments as of the next claim, in applied revision order.
    // Never include them in approval references or alter older assessments.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    verdicts: Vec<Option<Verdict>>,
}

// Retain an integrity check for rejected and expired proposals too. These
// outcomes are never appended to the permanent list of approved changes.
impl Audit {
    fn checksum(&self, number: u64, log: &[Change]) -> String {
        // The empty projection retains the original checkpoint format.
        let value = if self.verdicts.is_empty() {
            json!(["strategy-review-v1", number, head(log), self.offer])
        } else {
            json!([
                "strategy-review-v2",
                number,
                head(log),
                self.offer,
                self.verdicts
            ])
        };
        digest(&value.to_string())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Change {
    cycle: u64,
    attempt: u64,
    finished: Timestamp,
    applied: Timestamp,
    // Canonical source order. Missing snapshots on older removals cannot
    // be reconstructed after the underlying facts have changed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    retired: Option<Vec<Standing>>,
    proposal: Revision,
    proof: Proof,
    reference: String,
}

impl Change {
    fn head(&self) -> String {
        let entry = match &self.retired {
            Some(snapshot) => json!([self.reference, self.applied, snapshot]),
            None => json!([self.reference, self.applied]),
        };
        digest(&entry.to_string())
    }
}

fn head(log: &[Change]) -> String {
    log.last()
        .map_or_else(|| digest("initial-strategy-v1"), Change::head)
}

struct Scope<'a> {
    state: &'a State,
    row: &'a Record,
    cycle: u64,
    attempt: u64,
    finished: Timestamp,
}

impl<'a> Scope<'a> {
    fn new(state: &'a State, row: &'a Record, c: &Cycle) -> Self {
        Self {
            state,
            row,
            cycle: c.number,
            attempt: c.last_attempt,
            finished: c.finished,
        }
    }

    fn reference(&self, log: &[Change], proposal: &Revision, proof: &Proof) -> String {
        let row = self.row;
        digest(
            &json!([
                "strategy-change-v1",
                row.id,
                row.session,
                row.role,
                row.at,
                row.every_secs,
                self.state.objective_sha256,
                self.state.policy,
                self.state.max_runs,
                self.cycle,
                self.attempt,
                self.finished,
                head(log),
                proposal,
                proof
            ])
            .to_string(),
        )
    }
}

// A change sealed after cycle n affects claims in cycle n+1. Never reuse
// retired IDs, so a newer generation cannot inherit approval or credit.
fn milestone<'a>(base: &'a Strategy, log: &'a [Change], id: &str) -> Option<&'a Milestone> {
    if log
        .iter()
        .any(|c| c.proposal.from.iter().any(|old| old == id))
    {
        return None;
    }
    base.milestones
        .iter()
        .chain(log.iter().flat_map(|c| &c.proposal.to))
        .find(|m| m.id == id)
}

fn catalogue<'a>(base: &'a Strategy, log: &'a [Change]) -> impl Iterator<Item = &'a Milestone> {
    base.milestones
        .iter()
        .chain(log.iter().flat_map(|c| &c.proposal.to))
}

fn fits(team: &Team, policy: &Strategy, log: &[Change], proposal: &Revision) -> bool {
    let Some(limit) = &policy.evolution else {
        return false;
    };
    if log.len() >= limit.max_changes as usize
        || !proposal.valid()
        || proposal
            .from
            .iter()
            .any(|id| milestone(policy, log, id).is_none())
    {
        return false;
    }
    let size = log.iter().fold(policy.milestones.len(), |n, c| {
        n + c.proposal.to.len() - c.proposal.from.len()
    });
    if size + proposal.to.len() - proposal.from.len() > 8 {
        return false;
    }
    let mut ids = BTreeSet::new();
    let mut objectives = BTreeSet::new();
    for m in catalogue(policy, log) {
        ids.insert(&m.id);
        objectives.insert(m.objective.split_whitespace().collect::<Vec<_>>());
    }
    proposal.to.iter().all(|m| {
        team.scouts.iter().any(|s| s.domain == m.domain)
            && ids.insert(&m.id)
            && objectives.insert(m.objective.split_whitespace().collect::<Vec<_>>())
    })
}

impl Proof {
    fn valid(&self, team: &Team, revision: &Revision, at: Timestamp) -> bool {
        self.domains[0] != self.domains[1]
            && self.anchors[0].topic_id() != self.anchors[1].topic_id()
            && self
                .anchors
                .iter()
                .zip(&revision.keys)
                .all(|(a, k)| &a.key == k && !a.shared() && a.valid(team, at))
            && revision.to.iter().all(|m| self.domains.contains(&m.domain))
    }
}

impl Archive {
    pub(in crate::schedules::team) fn effective<'a>(
        &self,
        base: &'a Strategy,
    ) -> Cow<'a, Strategy> {
        if self.revisions.is_empty() {
            return Cow::Borrowed(base);
        }
        let mut active = base.clone();
        for change in &self.revisions {
            active
                .milestones
                .retain(|m| !change.proposal.from.contains(&m.id));
            active.milestones.extend_from_slice(&change.proposal.to);
        }
        Cow::Owned(active)
    }

    fn before(&self, cycle: u64) -> &[Change] {
        &self.revisions[..self.revisions.partition_point(|c| c.cycle < cycle)]
    }

    pub(in crate::schedules::team) fn milestone_at<'a>(
        &'a self,
        team: &'a Team,
        id: &str,
        cycle: u64,
    ) -> Option<&'a Milestone> {
        milestone(team.strategy.as_ref()?, self.before(cycle), id)
    }

    pub(super) fn active_count(&self, base: &Strategy, cycle: u64) -> usize {
        self.before(cycle)
            .iter()
            .fold(base.milestones.len(), |n, c| {
                n + c.proposal.to.len() - c.proposal.from.len()
            })
    }

    pub(super) fn evolution_view(
        &self,
        state: &State,
        base: &Strategy,
        config: &Evolution,
        at: Timestamp,
        pending: Option<&str>,
    ) -> Value {
        let active = self
            .organization
            .as_ref()
            .map_or(state.policy.scouts.as_slice(), |o| o.active());
        let domains: Vec<_> = state
            .policy
            .scouts
            .iter()
            .filter(|s| active.iter().any(|a| a.domain == s.domain))
            .map(|s| &s.domain)
            .collect();
        let coverage: std::collections::BTreeMap<_, _> = domains
            .iter()
            .map(|d| (*d, self.coverage(state, d, at)))
            .collect();
        let used: Vec<_> = catalogue(base, &self.revisions).map(|m| &m.id).collect();
        let evaluation = Evaluation {
            archive: self,
            state,
            at,
            pending,
        };
        let history: Vec<_> = self
            .revisions
            .iter()
            .enumerate()
            .map(|(i, c)| evaluation.brief(i, c))
            .collect();
        let initial = base.milestones.iter().map(|m| m.id.as_str());
        let introduced = self
            .revisions
            .iter()
            .flat_map(|c| &c.proposal.to)
            .map(|m| m.id.as_str());
        json!({
            "max_changes": config.max_changes,
            "remaining": (config.max_changes as usize).saturating_sub(self.revisions.len()),
            "domains": domains,
            "coverage": coverage,
            "used_ids": used,
            "verdicts": evaluation.verdict_totals(),
            "initial": evaluation.summary(initial),
            "summary": evaluation.summary(introduced),
            "history": history,
        })
    }

    fn verdicts(&self) -> &[Option<Verdict>] {
        self.cycles
            .front()
            .and_then(|c| c.evolution.as_ref())
            .map_or(&[], |a| &a.verdicts)
    }

    // Ratings can arrive while paused or between claims. Only the boundary
    // records a snapshot, leaving enough information to replay that cycle.
    pub(super) fn project_verdicts(&mut self, verdicts: &Verdicts) {
        let Some(cycle) = self.cycles.front_mut() else {
            return;
        };
        let Some(audit) = &mut cycle.evolution else {
            return;
        };
        audit.verdicts = self
            .revisions
            .iter()
            .map(|c| verdicts.get(&c.reference).copied())
            .collect();
        while audit.verdicts.last() == Some(&None) {
            audit.verdicts.pop();
        }
        audit.fingerprint = audit.checksum(cycle.number, &self.revisions);
    }

    pub(super) fn assess_revision(
        &self,
        state: &State,
        board: &Board,
        reason: Reason,
        at: Timestamp,
    ) -> Option<Audit> {
        let policy = state.policy.strategy.as_ref()?;
        policy.evolution.as_ref()?;
        let audit = |offer: Option<Offer>| {
            let mut audit = Audit {
                fingerprint: String::new(),
                offer,
                verdicts: self.verdicts().to_vec(),
            };
            audit.fingerprint = audit.checksum(self.count() + 1, &self.revisions);
            Some(audit)
        };
        if reason != Reason::Completed {
            return audit(None);
        }
        let Some(Reply::Report {
            revision: Some(proposal),
            ..
        }) = state
            .turns
            .last()
            .and_then(|t| t.settled.as_ref())
            .and_then(|s| s.reply.as_ref())
        else {
            return audit(None);
        };
        let scoped = fits(&state.policy, policy, &self.revisions, proposal);
        let proof = if scoped {
            let visible = board.brief_with_keys().1;
            self.evidence_pair(state, board, &visible, &proposal.keys, at, |left, right| {
                proposal
                    .to
                    .iter()
                    .all(|m| m.domain == left || m.domain == right)
            })
            .map(|(anchors, domains, _)| Proof { anchors, domains })
        } else {
            None
        };
        let (status, blocked_by) = if !scoped {
            (Outcome::Dismissed, Some(Block::Scope))
        } else if proof.is_none() {
            (Outcome::Dismissed, Some(Block::Evidence))
        } else if !state.another_survey_fits() {
            (Outcome::Expired, None)
        } else {
            (Outcome::Proposed, None)
        };
        audit(Some(Offer {
            proposal: (**proposal).clone(),
            proof,
            status,
            blocked_by,
        }))
    }

    fn blocker(
        &self,
        state: &State,
        proposal: &Revision,
        proof: &Proof,
        at: Timestamp,
    ) -> Option<Block> {
        let Some(base) = state.policy.strategy.as_ref() else {
            return Some(Block::Scope);
        };
        if !fits(&state.policy, base, &self.revisions, proposal) {
            return Some(Block::Scope);
        }
        let scouts = self
            .organization
            .as_ref()
            .map_or(state.policy.scouts.as_slice(), |o| o.active());
        // A new target first needs a survey and a synthesis to open an
        // agenda item. Its earliest probe is in the following cycle.
        let after_intake = self.attempts().saturating_add(scouts.len() as u64 + 1);
        if !proposal.to.is_empty()
            && self
                .strategy_limit(state, base, self.investments.len() as u32, after_intake)
                .is_some()
        {
            return Some(Block::Budget);
        }
        if proposal
            .to
            .iter()
            .any(|m| !scouts.iter().any(|s| s.domain == m.domain))
        {
            return Some(Block::Domain);
        }
        if !proof.valid(&state.policy, proposal, at) {
            return Some(Block::Evidence);
        }
        for anchor in &proof.anchors {
            if matches!(
                self.rating(&anchor.key),
                Some(Rating::Disputed | Rating::Irrelevant)
            ) {
                return Some(Block::Feedback);
            }
            if self.disputes.contains_key(&anchor.key)
                || self.knowledge.get(&anchor.key).is_none_or(|fact| {
                    fact.needs_review || Seed::local(&fact.current, fact.verified_at) != *anchor
                })
            {
                return Some(Block::Evidence);
            }
        }
        None
    }

    pub(super) fn seal_revision(
        &mut self,
        row: &Record,
        state: &State,
        votes: &StrategyVotes,
        at: Timestamp,
    ) -> Result<(), String> {
        let Some(cycle) = self.cycles.front() else {
            return Ok(());
        };
        let Some(offer) = cycle.evolution.as_ref().and_then(|a| a.offer.as_ref()) else {
            return Ok(());
        };
        let Some(proof) = &offer.proof else {
            return Ok(());
        };
        let reference =
            Scope::new(state, row, cycle).reference(&self.revisions, &offer.proposal, proof);
        let (status, blocked_by) = match votes.get(&reference) {
            Some(StrategyAction::Reject) => (Outcome::Rejected, None),
            Some(StrategyAction::Approve) => {
                if let Some(reason) = self.blocker(state, &offer.proposal, proof, at) {
                    (Outcome::Blocked, Some(reason))
                } else {
                    self.revisions.push(Change {
                        cycle: cycle.number,
                        attempt: cycle.last_attempt,
                        finished: cycle.finished,
                        applied: at,
                        retired: self.retirement(state, &offer.proposal.from, at),
                        proposal: offer.proposal.clone(),
                        proof: proof.clone(),
                        reference,
                    });
                    (Outcome::Applied, None)
                }
            }
            _ => (Outcome::Expired, None),
        };
        let number = cycle.number;
        let audit = self
            .cycles
            .front_mut()
            .and_then(|c| c.evolution.as_mut())
            .ok_or("missing strategy review")?;
        let offer = audit.offer.as_mut().ok_or("missing strategy proposal")?;
        offer.status = status;
        offer.blocked_by = blocked_by;
        audit.fingerprint = audit.checksum(number, &self.revisions);
        Ok(())
    }

    pub(super) fn valid_evolution(&self, state: &State, row: &Record) -> bool {
        let Some(base) = state
            .policy
            .strategy
            .as_ref()
            .filter(|p| p.evolution.is_some())
        else {
            return self.revisions.is_empty() && self.cycles.iter().all(|c| c.evolution.is_none());
        };
        if base
            .evolution
            .as_ref()
            .is_none_or(|e| self.revisions.len() > e.max_changes as usize)
        {
            return false;
        }
        let mut previous = 0;
        let mut attempt = 0;
        let mut at = None;
        let registered = state.registered_domains();
        for (index, c) in self.revisions.iter().enumerate() {
            let prefix = &self.revisions[..index];
            let scope = Scope {
                state,
                row,
                cycle: c.cycle,
                attempt: c.attempt,
                finished: c.finished,
            };
            if c.cycle <= previous
                || c.cycle > self.count()
                || c.attempt <= attempt
                || c.attempt > self.attempts()
                || c.applied < c.finished
                || at.is_some_and(|t| t > c.finished)
                || !fits(&state.policy, base, prefix, &c.proposal)
                || !self.valid_retirement(state, c)
                || !c.proof.domains.iter().all(|d| registered.contains(d))
                || !c.proof.valid(&state.policy, &c.proposal, c.finished)
                || !c.proof.valid(&state.policy, &c.proposal, c.applied)
                || c.reference != scope.reference(prefix, &c.proposal, &c.proof)
            {
                return false;
            }
            previous = c.cycle;
            attempt = c.attempt;
            at = Some(c.applied);
        }
        let mut after = self.organization.as_ref();
        for cycle in &self.cycles {
            let active = after.map_or(state.policy.scouts.as_slice(), |o| o.active());
            after = cycle.governance.as_ref().map(|g| &g.before);
            let Some(audit) = &cycle.evolution else {
                return false;
            };
            let prefix = self.before(cycle.number.saturating_add(1));
            if audit.verdicts.len() > self.before(cycle.number).len()
                || audit.verdicts.last() == Some(&None)
                || audit.fingerprint != audit.checksum(cycle.number, prefix)
            {
                return false;
            }
            let change = prefix.last().filter(|c| c.cycle == cycle.number);
            let Some(offer) = &audit.offer else {
                if change.is_some() {
                    return false;
                }
                continue;
            };
            if cycle.reason != Reason::Completed
                || offer.blocked_by.is_some()
                    != matches!(offer.status, Outcome::Blocked | Outcome::Dismissed)
            {
                return false;
            }
            let Some(proof) = &offer.proof else {
                if change.is_some() || offer.status != Outcome::Dismissed {
                    return false;
                }
                continue;
            };
            let roster = cycle
                .governance
                .as_ref()
                .map_or(state.policy.scouts.as_slice(), |g| g.before.active());
            if !fits(
                &state.policy,
                base,
                self.before(cycle.number),
                &offer.proposal,
            ) || !proof.valid(&state.policy, &offer.proposal, cycle.finished)
                || !proof
                    .domains
                    .iter()
                    .all(|d| roster.iter().any(|s| s.domain == *d))
            {
                return false;
            }
            match change {
                Some(c)
                    if offer.status == Outcome::Applied
                        && c.attempt == cycle.last_attempt
                        && c.finished == cycle.finished
                        && cycle.governance.as_ref().is_none_or(|g| g.at == c.applied)
                        && c.proposal
                            .to
                            .iter()
                            .all(|m| active.iter().any(|s| s.domain == m.domain))
                        && !c.proposal.keys.iter().any(|k| {
                            cycle.feedback.get(k).is_some_and(|m| {
                                matches!(m.rating, Rating::Irrelevant | Rating::Disputed)
                            })
                        })
                        && c.proposal == offer.proposal
                        && &c.proof == proof
                        && (cycle.number != self.count()
                            || state.turns.first().is_some_and(|t| t.started == c.applied)) => {}
                None if matches!(
                    offer.status,
                    Outcome::Blocked | Outcome::Rejected | Outcome::Expired
                ) => {}
                _ => return false,
            }
        }
        true
    }
}

impl Record {
    pub(in crate::schedules) fn rate_revision(
        &self,
        verdicts: &mut Verdicts,
        reference: &str,
        verdict: Option<Verdict>,
    ) -> Result<(), String> {
        let log = &self
            .team
            .as_ref()
            .and_then(|state| state.archive.as_ref())
            .ok_or("missing patrol archive")?
            .revisions;
        let applied = |r: &str| log.iter().any(|change| change.reference == r);
        if !applied(reference) {
            return Err("no matching applied strategy revision".into());
        }
        verdicts.retain(|r, _| applied(r));
        if let Some(value) = verdict {
            verdicts.insert(reference.to_owned(), value);
        } else {
            verdicts.remove(reference);
        }
        Ok(())
    }

    pub(in crate::schedules) fn strategy_review(
        &self,
        decisions: &mut Decisions,
        request: Option<(&str, StrategyAction)>,
    ) -> Result<Value, String> {
        let state = self.team.as_ref().ok_or("missing team")?;
        let base = state
            .policy
            .strategy
            .as_ref()
            .filter(|s| s.evolution.is_some())
            .ok_or("strategy evolution is disabled")?;
        let closed = state.closed();
        let open = closed.is_some() && self.next_due.is_some();
        let mut archive = closed
            .map(|p| p.0)
            .or_else(|| state.archive.clone())
            .ok_or("missing patrol archive")?;
        let now = Timestamp::now();
        let at = if open {
            self.next_due.unwrap_or(now).max(now)
        } else {
            now
        };
        if open {
            archive.seal_owner(self, state, decisions, at)?;
        } else {
            archive.project_verdicts(&decisions.verdicts);
        }
        let votes = &mut decisions.strategy;
        let strategy = archive.strategy_view(state, base, at);
        let mut revision = Value::Null;
        let mut matched = false;
        if let Some(cycle) = archive.cycles.front()
            && let Some(offer) = cycle.evolution.as_ref().and_then(|a| a.offer.as_ref())
        {
            revision = json!({
                "proposal": offer.proposal,
                "status": offer.status,
                "blocked_by": offer.blocked_by,
                "pending": null,
            });
            if let Some(proof) = &offer.proof {
                revision["domains"] = json!(proof.domains);
                if open {
                    let reference = Scope::new(state, self, cycle).reference(
                        &archive.revisions,
                        &offer.proposal,
                        proof,
                    );
                    let block = archive.blocker(state, &offer.proposal, proof, at);
                    if let Some(reason) = block {
                        revision["blocked_by"] = json!(reason);
                        revision["status"] = json!(Outcome::Blocked);
                    }
                    if let Some((_, action)) = request.filter(|(r, _)| *r == reference) {
                        if action == StrategyAction::Approve && block.is_some() {
                            return Err("strategy revision is no longer eligible".into());
                        }
                        matched = true;
                        votes.clear();
                        if action != StrategyAction::Clear {
                            votes.insert(reference.clone(), action);
                        }
                    }
                    revision["supersedes"] =
                        json!(archive.affected_agenda(state, &offer.proposal.from, at));
                    revision["will_apply"] = json!(
                        block.is_none() && votes.get(&reference) == Some(&StrategyAction::Approve)
                    );
                    revision["reference"] = json!(reference);
                    revision["pending"] = json!(votes.get(&reference));
                }
            }
        }
        if request.is_some() && !matched {
            return Err("no matching open strategy revision".into());
        }
        let evaluation = Evaluation {
            archive: &archive,
            state,
            at,
            pending: archive.pending_milestone(state),
        };
        let history: Vec<_> = archive
            .revisions
            .iter()
            .enumerate()
            .map(|(i, c)| evaluation.detail(i, c))
            .collect();
        Ok(json!({
            "id": self.id,
            "attempt": self.attempts,
            "open": open,
            "strategy": strategy,
            "revision": revision,
            "history": history,
        }))
    }
}
