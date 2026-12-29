//! Owner decisions are bound to one closed cycle. The next cycle's first
//! durable claim is the only place a change can become effective.
use super::patrol::learning::Feedback;
use super::{Proposal, Record, State, planning::Decision};
use crate::schedules::signals::{Rating, Ratings, Vote, Votes};
use jiff::Timestamp;
use nuo_persistence::config::{Scout, Team};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Roster {
    active: Vec<Scout>,
    // Evidence retains its original attribution. A merger only changes
    // which assignment may consult that history.
    merged: BTreeMap<String, String>,
}

impl Roster {
    fn valid(&self, policy: &Team) -> bool {
        let mut seen = BTreeSet::new();
        (2..=8).contains(&self.active.len())
            && policy
                .patrol
                .is_some_and(|p| self.active.len() < p.runs_per_cycle as usize)
            && self
                .active
                .iter()
                .all(|s| seen.insert(&s.domain) && registered(policy, &s.domain) == Some(s))
            && self.merged.iter().all(|(from, into)| {
                !seen.contains(from)
                    && registered(policy, from).is_some()
                    && seen.contains(into)
                    && !self.merged.contains_key(into)
            })
    }

    fn changed(&self, policy: &Team, proposal: &Proposal) -> Option<Self> {
        let mut next = self.clone();
        match proposal {
            Proposal::Add { domain, .. } => {
                let candidate = policy
                    .governance
                    .as_ref()?
                    .candidates
                    .iter()
                    .find(|s| s.domain == *domain)?;
                // Explicit readmission ends inheritance for this source.
                next.merged.remove(domain);
                next.active.push(candidate.clone());
            }
            Proposal::Merge { domain, into, .. } => {
                if !self.active.iter().any(|s| s.domain == *into) {
                    return None;
                }
                next.active.retain(|s| s.domain != *domain);
                for target in next.merged.values_mut() {
                    if target == domain {
                        *target = into.clone();
                    }
                }
                next.merged.insert(domain.clone(), into.clone());
            }
            Proposal::Retire { domain, .. } => {
                next.active.retain(|s| s.domain != *domain);
                next.merged.retain(|_, target| target != domain);
            }
            Proposal::Focus { .. } => return None,
        }
        (next.active.len() != self.active.len() && next.valid(policy)).then_some(next)
    }
}

fn registered<'a>(policy: &'a Team, domain: &str) -> Option<&'a Scout> {
    policy
        .scouts
        .iter()
        .chain(&policy.governance.as_ref()?.candidates)
        .find(|s| s.domain == domain)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Change {
    id: String,
    proposal: Proposal,
    prior: Roster,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Organization {
    roster: Roster,
    revision: u64,
    undo: Option<Change>,
    // Repeating the same suggestion next cycle must not override an owner veto.
    auto_blocked: BTreeSet<String>,
}

impl Organization {
    pub fn initial(policy: &Team) -> Option<Self> {
        policy.governance.as_ref()?;
        Some(Self {
            roster: Roster {
                active: policy.scouts.clone(),
                merged: BTreeMap::new(),
            },
            revision: 0,
            undo: None,
            auto_blocked: BTreeSet::new(),
        })
    }

    pub fn active(&self) -> &[Scout] {
        &self.roster.active
    }

    pub fn inherited(&self, domain: &str, origins: &BTreeSet<String>) -> bool {
        origins.iter().any(|source| {
            self.roster
                .merged
                .get(source)
                .is_some_and(|target| target == domain)
        })
    }

    pub fn valid(&self, policy: &Team) -> bool {
        self.roster.valid(policy)
            && self
                .auto_blocked
                .iter()
                .all(|d| registered(policy, d).is_some())
            && self.undo.as_ref().is_none_or(|u| {
                u.id.len() == 64
                    && u.id.bytes().all(|b| b.is_ascii_hexdigit())
                    && u.prior.valid(policy)
                    && u.prior.changed(policy, &u.proposal).as_ref() == Some(&self.roster)
            })
    }

    pub fn view(&self) -> Value {
        json!({"active":self.roster.active,"merged":self.roster.merged,"revision":self.revision,
            "auto_blocked":self.auto_blocked,"reversible":self.undo.as_ref().map(|u|json!({"id":u.id,"proposal":u.proposal}))})
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Status {
    Pending,
    Blocked,
    Approved,
    AutoApproved,
    Rejected,
    Revoked,
    Expired,
    Applied,
    AutoApplied,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    id: String,
    proposal: Proposal,
    status: Status,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Boundary {
    pub before: Organization,
    pub at: Timestamp,
    votes: Votes,
    proposals: Vec<Entry>,
    reverted: Option<String>,
}

pub(super) struct Resolution {
    pub audit: Boundary,
    pub next: Organization,
}

pub(super) struct Review<'a> {
    pub row: &'a Record,
    pub state: &'a State,
    pub org: &'a Organization,
    pub decision: &'a Decision,
    pub feedback: &'a Feedback,
    pub attempt: u64,
    pub finished: Timestamp,
}

impl Review<'_> {
    fn reference(&self, proposal: &Proposal) -> String {
        let identity = json!([
            self.row.id,
            self.row.session,
            self.row.role,
            self.row.at,
            self.row.every_secs,
            self.state.policy,
            self.state.objective_sha256,
            self.state.max_runs,
            self.attempt,
            self.finished,
            self.org.revision,
            proposal
        ]);
        hex::encode(Sha256::digest(identity.to_string()))
    }

    fn affordable(&self, roster: &Roster) -> bool {
        self.attempts_left() > roster.active.len() as u64
    }

    fn attempts_left(&self) -> u64 {
        u64::from(self.state.max_runs).saturating_sub(self.attempt)
    }

    fn resolve(&self, ballot: &Votes, at: Timestamp) -> Result<Resolution, String> {
        let policy = &self.state.policy;
        let config = policy.governance.as_ref().ok_or("governance is disabled")?;
        let mut next = self.org.clone();
        let mut audit = Boundary {
            before: self.org.clone(),
            at,
            votes: Votes::new(),
            proposals: Vec::new(),
            reverted: None,
        };
        let mut manual = None;
        let mut automatic = None;
        if let Some(undo) = &self.org.undo
            && ballot.get(&undo.id) == Some(&Vote::Revoke)
        {
            if !self.affordable(&undo.prior) {
                return Err("insufficient remaining attempts to restore roster".into());
            }
            audit.votes.insert(undo.id.clone(), Vote::Revoke);
            audit.reverted = Some(undo.id.clone());
            next.roster = undo.prior.clone();
            next.undo = None;
            if let Proposal::Add { domain, .. } = &undo.proposal {
                next.auto_blocked.insert(domain.clone());
            }
        }
        for proposal in self.decision.proposals() {
            if matches!(proposal, Proposal::Focus { .. }) {
                continue;
            }
            let id = self.reference(proposal);
            let candidate = self
                .org
                .roster
                .changed(policy, proposal)
                .filter(|r| self.affordable(r));
            let vote = ballot.get(&id).copied();
            let mut status = Status::Pending;
            if let Some(v) = vote {
                audit.votes.insert(id.clone(), v);
            }
            match (vote, candidate) {
                (Some(Vote::Reject | Vote::Revoke), _) => {
                    status = if vote == Some(Vote::Reject) {
                        Status::Rejected
                    } else {
                        Status::Revoked
                    };
                    if let Proposal::Add { domain, .. } = proposal
                        && registered(policy, domain).is_some()
                    {
                        next.auto_blocked.insert(domain.clone());
                    }
                }
                (Some(Vote::Approve), None) => {
                    return Err("proposal exceeds roster, grant or remaining budget limits".into());
                }
                (None, None) => status = Status::Blocked,
                (Some(Vote::Approve), Some(roster)) => {
                    if manual.is_some() || audit.reverted.is_some() {
                        return Err("only one roster change per cycle".into());
                    }
                    manual = Some((audit.proposals.len(), roster));
                }
                (None, Some(roster)) => {
                    if let Proposal::Add { domain, key, .. } = proposal
                        && automatic.is_none()
                        && config.auto_add.contains(domain)
                        && !self.feedback.get(key).is_some_and(|mark| {
                            matches!(mark.rating, Rating::Disputed | Rating::Irrelevant)
                        })
                        && !self.org.auto_blocked.contains(domain)
                        && self.decision.auto_current(
                            key,
                            at,
                            policy.patrol.ok_or("missing patrol")?.recheck_after_secs,
                        )
                    {
                        automatic = Some((audit.proposals.len(), roster));
                    }
                }
            }
            audit.proposals.push(Entry {
                id,
                proposal: proposal.clone(),
                status,
            });
        }
        let explicit = manual.is_some();
        if audit.reverted.is_none()
            && let Some((i, roster)) = manual.or(automatic)
        {
            let entry = &mut audit.proposals[i];
            entry.status = if explicit {
                Status::Approved
            } else {
                Status::AutoApproved
            };
            match &entry.proposal {
                Proposal::Add { domain, .. } => {
                    next.auto_blocked.remove(domain);
                }
                Proposal::Retire { domain, .. } | Proposal::Merge { domain, .. } => {
                    next.auto_blocked.insert(domain.clone());
                }
                Proposal::Focus { .. } => unreachable!(),
            }
            next.undo = Some(Change {
                id: entry.id.clone(),
                proposal: entry.proposal.clone(),
                prior: self.org.roster.clone(),
            });
            next.roster = roster;
        }
        if next.roster != self.org.roster {
            next.revision = next
                .revision
                .checked_add(1)
                .ok_or("roster revision overflow")?;
        }
        Ok(Resolution { audit, next })
    }

    pub fn seal(&self, ballot: &Votes, at: Timestamp) -> Result<Resolution, String> {
        let mut resolution = self.resolve(ballot, at)?;
        for entry in &mut resolution.audit.proposals {
            entry.status = match entry.status {
                Status::Approved => Status::Applied,
                Status::AutoApproved => Status::AutoApplied,
                Status::Pending => Status::Expired,
                status => status,
            };
        }
        Ok(resolution)
    }

    fn review(
        &self,
        ballot: &mut Votes,
        request: Option<(Vote, &str)>,
        at: Timestamp,
    ) -> Result<Value, String> {
        let mut resolution = self.resolve(ballot, at)?;
        if let Some((vote, reference)) = request {
            let status = resolution
                .audit
                .proposals
                .iter()
                .find(|e| e.id == reference)
                .map(|e| e.status);
            let undo = self.org.undo.as_ref().is_some_and(|u| u.id == reference);
            let permitted = match vote {
                Vote::Approve => matches!(
                    status,
                    Some(Status::Pending | Status::AutoApproved | Status::Approved)
                ),
                Vote::Reject => matches!(
                    status,
                    Some(
                        Status::Pending | Status::AutoApproved | Status::Rejected | Status::Blocked
                    )
                ),
                Vote::Revoke => {
                    undo || matches!(
                        status,
                        Some(Status::Approved | Status::AutoApproved | Status::Revoked)
                    )
                }
            };
            if !permitted {
                return Err("unknown, stale or ineligible governance decision".into());
            }
            let mut votes = resolution.audit.votes;
            votes.insert(reference.to_owned(), vote);
            resolution = self.resolve(&votes, at)?;
        }
        *ballot = resolution.audit.votes.clone();
        let mut view = self.org.view();
        view["proposals"] = json!(resolution.audit.proposals);
        view["next_roster"] = json!(resolution.next.active());
        view["reverting"] = json!(resolution.audit.reverted);
        Ok(view)
    }
}

impl Boundary {
    pub fn verify(&self, review: &Review<'_>, after: &Organization) -> Result<(), String> {
        let sealed = review.seal(&self.votes, self.at)?;
        if &sealed.audit != self || &sealed.next != after {
            return Err("inconsistent roster transition".into());
        }
        Ok(())
    }
}

impl State {
    pub(super) fn scouts(&self) -> &[Scout] {
        self.archive
            .as_ref()
            .and_then(|a| a.organization.as_ref())
            .map_or(self.policy.scouts.as_slice(), Organization::active)
    }

    pub(super) fn registered_domains(&self) -> Vec<String> {
        self.policy
            .scouts
            .iter()
            .chain(self.policy.governance.iter().flat_map(|g| &g.candidates))
            .map(|s| s.domain.clone())
            .collect()
    }
}

impl Record {
    #[cfg(test)]
    pub(in crate::schedules) fn governance_review(
        &self,
        ballot: &mut Votes,
        request: Option<(Vote, &str)>,
    ) -> Result<Value, String> {
        self.governance_review_at(ballot, request, Timestamp::now())
    }

    pub(in crate::schedules) fn governance_review_with_ratings(
        &self,
        ballot: &mut Votes,
        request: Option<(Vote, &str)>,
        ratings: &Ratings,
    ) -> Result<Value, String> {
        self.governance_preview(ballot, request, Timestamp::now(), ratings)
    }

    #[cfg(test)]
    pub(super) fn governance_review_at(
        &self,
        ballot: &mut Votes,
        request: Option<(Vote, &str)>,
        now: Timestamp,
    ) -> Result<Value, String> {
        self.governance_preview(ballot, request, now, &Default::default())
    }

    fn governance_preview(
        &self,
        ballot: &mut Votes,
        request: Option<(Vote, &str)>,
        now: Timestamp,
        ratings: &Ratings,
    ) -> Result<Value, String> {
        let state = self.team.as_ref().ok_or("schedule has no team")?;
        let org = state
            .archive
            .as_ref()
            .and_then(|a| a.organization.as_ref())
            .ok_or("governance is disabled")?;
        let mut view = if self.next_due.is_some() && state.completion().is_some() {
            let (mut closed, _) = state.closed().ok_or("missing planning cycle")?;
            closed.apply_ratings(self, state, ratings);
            closed.review(self, state, org)?.review(
                ballot,
                request,
                self.next_due.unwrap_or(now).max(now),
            )?
        } else {
            if request.is_some() {
                return Err("no open review window".into());
            }
            let mut v = org.view();
            v["proposals"] = json!([]);
            v["next_roster"] = Value::Null;
            v
        };
        view["id"] = json!(self.id);
        view["attempt"] = json!(self.attempts);
        Ok(view)
    }
}
