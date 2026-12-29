//! A planning report can recommend a subject or a roster change. Only the
//! host selects a delay, validates evidence and assigns an existing domain.
use super::{Archive, Board, Finding, Proposal, Reason, Reply, State, Work, proposals};
use super::{
    contract::MAX_ITEMS,
    knowledge::{MAX_DISPUTES, MAX_FACTS},
};
use crate::schedules::{ledger::Outcome, signals::Rating};
use jiff::Timestamp;
use nuo_persistence::config::Planning;
use nuo_protocol::untrusted::{self, Origin};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

/// Counts are per initial survey. A check cannot inflate its own track record.
/// Allocation uses the rolling window independently of lifetime totals.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Quality {
    surveys: u32,
    failed: u32,
    empty: u32,
    accepted: u32,
    confirmed: u32,
    contradicted: u32,
}

impl Quality {
    fn valid(self) -> bool {
        let max = MAX_ITEMS as u32;
        self.surveys <= 1
            && self.failed <= self.surveys
            && self.empty <= self.surveys - self.failed
            && self.accepted <= max * (self.surveys - self.failed - self.empty)
            && self.confirmed <= self.accepted
            && self.contradicted <= max * (self.surveys - self.failed - self.empty) - self.accepted
    }

    pub(super) fn includes(self, recent: &Self, evicted_cycles: u64) -> bool {
        self.surveys >= recent.surveys
            && u64::from(self.surveys - recent.surveys) <= evicted_cycles
            && self.failed >= recent.failed
            && self.empty >= recent.empty
            && self.accepted >= recent.accepted
            && self.confirmed >= recent.confirmed
            && self.contradicted >= recent.contradicted
            && self.failed <= self.surveys
            && self.empty <= self.surveys - self.failed
            && self.confirmed <= self.accepted
            && u64::from(self.accepted) + u64::from(self.contradicted)
                <= u64::from(self.surveys - self.failed - self.empty) * MAX_ITEMS as u64
    }

    pub(super) fn setbacks(self) -> u32 {
        self.failed.saturating_add(self.contradicted)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Pace {
    Degraded,
    HighPriorityChange,
    NewReview,
    Baseline,
    Quiet,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Priority {
    Recommended,
    HighPriorityChange,
    DeferredLead,
    SingleDomain,
    Emerging,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Focus {
    key: String,
    reason: Priority,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Decision {
    reason: Pace,
    quality: BTreeMap<String, Quality>,
    emerging: BTreeSet<String>,
    high_priority_changes: BTreeSet<String>,
    unresolved: BTreeSet<String>,
    reviewed: BTreeSet<String>,
    failed_checks: BTreeSet<String>,
    deferred_leads: BTreeSet<String>,
    single_domain: BTreeSet<String>,
    focus: BTreeMap<String, Focus>,
    proposals: Vec<Proposal>,
    /// Current-cycle supporters of visible additions. Historical agreement
    /// cannot grant automatic approval to a new proposal.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    auto_support: Support,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    verified: BTreeMap<String, Timestamp>,
    dismissed: usize,
}

type Support = BTreeMap<String, BTreeSet<String>>;

impl Decision {
    pub(super) fn proposals(&self) -> &[Proposal] {
        &self.proposals
    }

    pub(super) fn reviewed_successfully(&self, key: &str) -> bool {
        self.reviewed.contains(key)
            && !self.failed_checks.contains(key)
            && !self.unresolved.contains(key)
    }

    pub(super) fn has_auto_support(&self) -> bool {
        !self.auto_support.is_empty()
    }

    fn proposes_add(&self, key: &str) -> bool {
        self.proposals
            .iter()
            .any(|p| matches!(p, Proposal::Add { key: k, .. } if k == key))
    }

    /// Evidence eligibility only. The host checks the proposed domain
    /// against the owner's candidates and automatic approval list.
    pub(super) fn auto_current(&self, key: &str, at: Timestamp, ttl: u32) -> bool {
        self.auto_eligible(key)
            && self.verified.get(key).is_some_and(|t| {
                let age = at.as_nanosecond() - t.as_nanosecond();
                (0..i128::from(ttl) * 1_000_000_000).contains(&age)
            })
    }

    fn auto_eligible(&self, key: &str) -> bool {
        self.reason != Pace::Degraded
            && !self.single_domain.contains(key)
            && !self.unresolved.contains(key)
            && self.proposes_add(key)
            && self.auto_support.get(key).is_some_and(|domains| {
                domains.len() >= 2
                    && domains
                        .iter()
                        .all(|d| self.quality.get(d).is_some_and(|q| q.accepted > 0))
            })
    }

    pub(super) fn accumulate(&self, totals: &mut BTreeMap<String, Quality>) {
        for (domain, q) in &self.quality {
            let t = totals.entry(domain.clone()).or_default();
            t.surveys = t.surveys.saturating_add(q.surveys);
            t.failed = t.failed.saturating_add(q.failed);
            t.empty = t.empty.saturating_add(q.empty);
            t.accepted = t.accepted.saturating_add(q.accepted);
            t.confirmed = t.confirmed.saturating_add(q.confirmed);
            t.contradicted = t.contradicted.saturating_add(q.contradicted);
        }
    }

    pub(super) fn derive(
        state: &State,
        board: &Board,
        archive: &Archive,
        changes: &[Finding],
        outcome: Reason,
    ) -> Self {
        let previous = archive.last_decision();
        let mut decision = Self {
            reason: Pace::Baseline,
            quality: state.survey_quality(board),
            emerging: changes
                .iter()
                .filter(|f| {
                    archive
                        .knowledge
                        .get(&f.key)
                        .is_some_and(|v| v.previous.is_none())
                })
                .map(|f| f.key.clone())
                .collect(),
            high_priority_changes: changes
                .iter()
                .filter(|f| f.high())
                .map(|f| f.key.clone())
                .collect(),
            unresolved: BTreeSet::new(),
            reviewed: state
                .turns
                .iter()
                .filter_map(|turn| match &turn.work {
                    Work::Verify { key } | Work::VerifyDiscovery { key } => Some(key.clone()),
                    _ => None,
                })
                .collect(),
            failed_checks: state
                .turns
                .iter()
                .filter_map(|turn| {
                    let key = turn.work.key()?;
                    (turn.settled.as_ref()?.outcome != Outcome::Succeeded).then(|| key.to_owned())
                })
                .collect(),
            deferred_leads: BTreeSet::new(),
            single_domain: BTreeSet::new(),
            focus: BTreeMap::new(),
            proposals: Vec::new(),
            auto_support: Support::new(),
            verified: BTreeMap::new(),
            dismissed: 0,
        };

        // A cost stop may precede other domains' surveys. Include coverage
        // counters, but never make a plan from such a partial wave.
        let mut support = Support::new();
        let surveyed = state.turns.len() >= state.scouts().len();
        if surveyed {
            for (key, subject) in &board.subjects {
                if let Some(item) = subject.accepted() {
                    let domains = subject.supporters(item);
                    if domains.len() == 1 && subject.review.is_none() {
                        decision.single_domain.insert(key.clone());
                    }
                    support.insert(key.clone(), domains);
                } else {
                    decision.unresolved.insert(key.clone());
                }
            }
            for work in board.pending() {
                if let Work::Follow { key, .. } = work {
                    decision.deferred_leads.insert(key);
                }
            }
        }
        decision.reason = decision.pace(outcome, !changes.is_empty(), previous);
        if surveyed && outcome == Reason::Completed {
            decision.recommend(state, board, previous, &support);
            decision.select_focus(&support, archive);
            if state.policy.governance.is_some()
                && decision.reason != Pace::Degraded
                && board.dismissed_leads.is_empty()
            {
                // Follow-ups have already seen shared evidence. Count only
                // independent initial surveys toward automatic admission.
                for (key, subject) in &board.subjects {
                    if decision.proposes_add(key)
                        && let Some(fact) = archive.knowledge.get(key)
                    {
                        let supporters = subject.survey_supporters(&fact.current);
                        if supporters.len() < 2 {
                            continue;
                        }
                        decision.auto_support.insert(key.clone(), supporters);
                        decision.verified.insert(key.clone(), fact.verified_at);
                    }
                }
            }
        }
        decision
    }

    fn pace(&self, outcome: Reason, changed: bool, previous: Option<&Self>) -> Pace {
        if outcome != Reason::Completed
            || !self.failed_checks.is_empty()
            || self.quality.values().any(|q| q.failed > 0)
        {
            Pace::Degraded
        } else if !self.high_priority_changes.is_empty() {
            Pace::HighPriorityChange
        } else if self
            .unresolved
            .iter()
            .any(|k| previous.is_none_or(|p| !p.unresolved.contains(k)))
        {
            Pace::NewReview
        } else if !changed && self.unresolved.is_empty() && self.deferred_leads.is_empty() {
            Pace::Quiet
        } else {
            Pace::Baseline
        }
    }

    pub(super) fn interval(&self, policy: Planning, base: u32) -> u32 {
        match self.reason {
            Pace::HighPriorityChange | Pace::NewReview => policy.min_interval_secs,
            Pace::Degraded | Pace::Quiet => policy.max_interval_secs,
            Pace::Baseline => base,
        }
    }

    fn recommend(
        &mut self,
        state: &State,
        board: &Board,
        previous: Option<&Self>,
        support: &Support,
    ) {
        let Some(Reply::Report { proposals, .. }) = state
            .turns
            .last()
            .and_then(|t| t.settled.as_ref())
            .and_then(|s| s.reply.as_ref())
        else {
            return;
        };
        if proposals.is_empty() {
            return;
        }
        // The synthesizer may see only a subset of the accepted evidence.
        // Use the same bounded projection that supplied the report prompt.
        let (_, visible) = board.brief_with_keys();
        for proposal in proposals {
            let grounded = match proposal {
                Proposal::Add { key, .. } => visible.contains(key),
                Proposal::Merge {
                    domain, into, key, ..
                } => {
                    visible.contains(key)
                        && support
                            .get(key)
                            .is_some_and(|s| s.contains(domain) && s.contains(into))
                }
                Proposal::Retire { domain, .. } => {
                    self.quality.get(domain).is_some_and(|q| q.empty == 1)
                        && previous
                            .and_then(|p| p.quality.get(domain))
                            .is_some_and(|q| q.empty == 1)
                        && !support.values().any(|s| s.contains(domain))
                }
                Proposal::Focus { domain, key, .. } => {
                    visible.contains(key) && support.get(key).is_some_and(|s| s.contains(domain))
                }
            };
            if grounded {
                self.proposals.push(proposal.clone());
            } else {
                self.dismissed += 1;
            }
        }
    }

    // A focus consumes no extra attempt. It can only direct a scout to a
    // finding that scout supplied. Do not copy rationales into future prompts.
    fn select_focus(&mut self, support: &Support, archive: &Archive) {
        for (key, domains) in support {
            for domain in domains {
                if !archive
                    .knowledge
                    .get(key)
                    .is_some_and(|f| f.domains.contains(domain))
                {
                    continue;
                }
                let priority = if self.proposals.iter().any(
                    |p| matches!(p, Proposal::Focus {domain:d,key:k,..} if d==domain && k==key),
                ) {
                    Priority::Recommended
                } else if self.high_priority_changes.contains(key) {
                    Priority::HighPriorityChange
                } else if self.deferred_leads.contains(key) {
                    Priority::DeferredLead
                } else if self.single_domain.contains(key) {
                    Priority::SingleDomain
                } else if self.emerging.contains(key) {
                    Priority::Emerging
                } else {
                    continue;
                };
                let age = |subject: &str| {
                    archive
                        .decisions()
                        .position(|p| p.focus.get(domain).is_some_and(|f| f.key == subject))
                        .unwrap_or(usize::MAX)
                };
                if self.focus.get(domain).is_none_or(|old| {
                    priority < old.reason || priority == old.reason && age(key) > age(&old.key)
                }) {
                    self.focus.insert(
                        domain.clone(),
                        Focus {
                            key: key.clone(),
                            reason: priority,
                        },
                    );
                }
            }
        }
    }
}

impl State {
    fn survey_quality(&self, board: &Board) -> BTreeMap<String, Quality> {
        let mut metrics: BTreeMap<_, _> = self
            .domains()
            .into_iter()
            .map(|d| (d, Quality::default()))
            .collect();
        for turn in &self.turns {
            let Work::Survey { domain } = &turn.work else {
                continue;
            };
            let Some(done) = &turn.settled else { continue };
            let Some(q) = metrics.get_mut(domain) else {
                continue;
            };
            q.surveys = 1;
            if done.outcome != Outcome::Succeeded {
                q.failed = 1;
                continue;
            }
            let Some(Reply::Survey { findings, .. }) = &done.reply else {
                continue;
            };
            q.empty = u32::from(findings.is_empty());
            if self.turns.len() < self.scouts().len() {
                continue;
            }
            for f in findings {
                let Some(subject) = board.subjects.get(&f.key) else {
                    continue;
                };
                let Some(accepted) = subject.accepted() else {
                    continue;
                };
                if f.summary == accepted.summary && f.url == accepted.url {
                    q.accepted += 1;
                    q.confirmed += u32::from(subject.review.is_some());
                } else if f.summary != accepted.summary && subject.review.is_some() {
                    q.contradicted += 1;
                }
            }
        }
        metrics
    }
}

impl Archive {
    // Once a check has been deferred, give it precedence over equally
    // persistent disputes that were already given an independent turn.
    pub(super) fn waiting_for_review(&self) -> BTreeMap<String, usize> {
        let Some(latest) = self.last_decision() else {
            return BTreeMap::new();
        };
        latest
            .unresolved
            .iter()
            .map(|key| {
                let age = self
                    .decisions()
                    .take_while(|p| p.unresolved.contains(key) && !p.reviewed.contains(key))
                    .count();
                (key.clone(), age)
            })
            .collect()
    }

    pub(super) fn recent_quality(&self) -> BTreeMap<String, Quality> {
        let mut totals = BTreeMap::new();
        for plan in self.decisions() {
            plan.accumulate(&mut totals);
        }
        totals
    }

    pub(super) fn survey_guidance(&self, domain: &str, start: Timestamp, ttl: u32) -> String {
        let Some(plan) = self.last_decision() else {
            return String::new();
        };
        let mut text = String::new();
        if let Some(q) = plan.quality.get(domain) {
            if q.surveys == 0 || q.failed > 0 {
                text.push_str("\nThe previous survey missed coverage. Re-establish a baseline from available primary sources.");
            } else if q.empty > 0 {
                text.push_str("\nThe previous survey returned no findings. Check for gaps using another primary source within the assigned domain.");
            } else if q.contradicted > 0 {
                text.push_str("\nAn independent review contradicted a prior observation. Check dates and original sources carefully.");
            }
        }
        let useful = self
            .knowledge
            .iter()
            .filter(|(key, f)| {
                self.rating(key) == Some(Rating::Useful)
                    && f.domains.contains(domain)
                    && !f.expired(start, ttl)
            })
            .max_by_key(|(_, f)| self.research_weight(&f.current, start, ttl))
            .map(|(k, _)| k);
        if let Some(key) = useful.or_else(|| plan.focus.get(domain).map(|f| &f.key))
            && !matches!(
                self.rating(key),
                Some(Rating::Irrelevant | Rating::Disputed)
            )
            && let Some(fact) = self.knowledge.get(key)
            && fact.domains.contains(domain)
            && !fact.expired(start, ttl)
        {
            let data = untrusted::frame(Origin::Foreign, &json!({"key":key}).to_string());
            text.push_str("\nWithin this survey, prioritize checking the subject identified by this untrusted key. Seek independent primary evidence and continue covering the assigned domain.\n");
            text.push_str(&data);
        }
        text
    }

    pub(super) fn report_guidance(&self) -> String {
        let Some(plan) = self.last_decision() else {
            return String::new();
        };
        // Only host counters and owner-defined labels are included.
        let empty: Vec<_> = plan
            .quality
            .iter()
            .filter(|(_, q)| q.empty > 0)
            .map(|(d, _)| d)
            .collect();
        format!(
            "\nHost survey counters for recent cycles: {}. Domains with successful empty surveys last cycle: {}. Suggest retirement only after two consecutive successful empty surveys.",
            json!(self.recent_quality()),
            json!(empty)
        )
    }

    pub(super) fn planning_view(&self, policy: Planning, base: u32) -> Value {
        let Some(decision) = self.last_decision() else {
            return Value::Null;
        };
        let mut view = json!(decision);
        view["interval_secs"] = json!(decision.interval(policy, base));
        view["quality"] = json!(self.recent_quality());
        view["window_cycles"] = json!(self.decisions().count());
        view
    }
}

impl Decision {
    pub(super) fn validate(
        &self,
        domains: &[String],
        outcome: Reason,
        changes: &[String],
        previous: Option<&Self>,
        oldest_evicted: bool,
        attempts: usize,
    ) -> Result<(), String> {
        proposals::validate(&self.proposals, domains)?;
        let max_subjects = MAX_FACTS + MAX_DISPUTES + domains.len() * MAX_ITEMS;
        let expected = self.pace(outcome, !changes.is_empty(), previous);
        // Only novelty of an unresolved subject depends on an evicted cycle.
        let prior_unknown =
            oldest_evicted && expected == Pace::NewReview && self.reason == Pace::Baseline;
        if self.quality.len() != domains.len()
            || self
                .quality
                .iter()
                .any(|(d, q)| !domains.contains(d) || !q.valid())
            || self
                .quality
                .values()
                .map(|q| q.surveys as usize)
                .sum::<usize>()
                != attempts.min(domains.len())
            || self.reviewed.len() > attempts.saturating_sub(domains.len())
            || self.failed_checks.len() > attempts.saturating_sub(domains.len())
            || self
                .focus
                .iter()
                .any(|(d, f)| !domains.contains(d) || !Finding::valid_key(&f.key))
            || (outcome != Reason::Completed
                && (!self.focus.is_empty() || !self.proposals.is_empty()))
            || self.auto_support.keys().ne(self.verified.keys())
            || self.auto_support.keys().any(|key| !self.auto_eligible(key))
            || self.dismissed > proposals::MAX_PROPOSALS - self.proposals.len()
            || self
                .emerging
                .iter()
                .chain(&self.high_priority_changes)
                .any(|k| !changes.contains(k))
            || [
                &self.unresolved,
                &self.deferred_leads,
                &self.single_domain,
                &self.reviewed,
                &self.failed_checks,
            ]
            .iter()
            .any(|keys| keys.len() > max_subjects || keys.iter().any(|k| !Finding::valid_key(k)))
            || self
                .unresolved
                .iter()
                .any(|k| changes.contains(k) || self.single_domain.contains(k))
            || (!prior_unknown && self.reason != expected)
        {
            return Err("invalid patrol planning decision".into());
        }
        Ok(())
    }

    pub(super) fn validate_evidence(&self, archive: &Archive) -> Result<(), String> {
        for (key, supporters) in &self.auto_support {
            if !archive.knowledge.get(key).is_some_and(|fact| {
                !fact.needs_review
                    && supporters.is_subset(&fact.domains)
                    && self.verified.get(key) == Some(&fact.verified_at)
            }) {
                return Err("automatic roster approval has no supporting evidence".into());
            }
        }
        for (domain, focus) in &self.focus {
            if !archive
                .knowledge
                .get(&focus.key)
                .is_some_and(|fact| fact.domains.contains(domain) && !fact.needs_review)
            {
                return Err("patrol focus has no eligible evidence".into());
            }
        }
        Ok(())
    }
}
