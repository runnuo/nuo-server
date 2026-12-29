//! Replay only retained decisions and receipts. Every live question fits
//! inside HISTORY, so an evicted origin can never justify new work.
use super::super::Cycle;
use super::*;
use crate::schedules::team::exploration::valid_digest;

impl Archive {
    pub(super) fn items(&self, state: &State, now: Timestamp) -> Vec<Item<'_>> {
        let Some(policy) = state.policy.agenda else {
            return vec![];
        };
        let scouts = self
            .organization
            .as_ref()
            .map_or(state.policy.scouts.as_slice(), |o| o.active());
        self.issues()
            .map(|(born, issue)| {
                let decision = self
                    .cycles
                    .iter()
                    .find_map(|c| c.agenda.as_ref()?.decisions.get(&issue.id))
                    .copied();
                let receipts = self
                    .expeditions()
                    .map(|(_, r)| r)
                    .filter(|r| r.issue.as_ref() == Some(&issue.id));
                let (probes, result) =
                    receipts.fold((0, None), |(n, key), r| (n + 1, key.or(r.verified_key())));
                let status = match decision {
                    Some(Decision::Rejected) => Status::Rejected,
                    Some(Decision::Stopped) => Status::Stopped,
                    _ if result.is_some() => Status::Resolved,
                    _ if probes >= probe_limit(state) => Status::Exhausted,
                    _ if self.superseded(issue, born)
                        || (issue.request.milestone.is_some()
                            && issue.request.target(&state.policy, self).is_none()) =>
                    {
                        Status::Superseded
                    }
                    _ if state.policy.strategy.as_ref().is_some_and(|s| {
                        self.strategy_limit(
                            state,
                            s,
                            self.investments.len() as u32,
                            self.attempts(),
                        )
                        .is_some()
                    }) =>
                    {
                        Status::BudgetSpent
                    }
                    _ if self.count() >= born.saturating_add(policy.lifetime_cycles.into()) => {
                        Status::Expired
                    }
                    _ if issue.anchors.iter().any(|a| {
                        !a.valid(&state.policy, now)
                            || self.knowledge.get(&a.key).is_none_or(|f| {
                                f.needs_review || Seed::local(&f.current, f.verified_at) != *a
                            })
                    }) =>
                    {
                        Status::Invalidated
                    }
                    // Clearing negative feedback can restore a previously
                    // verified answer after another question was proposed.
                    _ if issue
                        .request
                        .target(&state.policy, self)
                        .is_some_and(|m| self.gap(state, m, now).is_none())
                        || issue
                            .domains
                            .iter()
                            .any(|d| !scouts.iter().any(|s| s.domain == *d))
                        || issue.request.keys.iter().any(|k| {
                            matches!(self.rating(k), Some(Rating::Disputed | Rating::Irrelevant))
                        }) =>
                    {
                        Status::Blocked
                    }
                    None => Status::Proposed,
                    _ if probes == 0 => Status::Active,
                    _ => Status::Deprioritized,
                };
                Item {
                    issue,
                    born,
                    probes,
                    decision,
                    status,
                    result,
                }
            })
            .collect()
    }

    pub(in crate::schedules::team::patrol) fn valid_agenda(&self, state: &State) -> bool {
        let Some(policy) = state.policy.agenda else {
            return self.cycles.iter().all(|c| c.agenda.is_none());
        };
        let lifetime = u64::from(policy.lifetime_cycles);
        let oldest = self.cycles.back().map_or(1, |c| c.number);
        let evicted = |cycle: &Cycle, id: &str| {
            oldest > 1
                && valid_digest(id)
                && cycle.number < oldest.saturating_add(lifetime)
                && !self.issues().any(|(_, i)| i.id == id)
        };
        let mut history = BTreeMap::<&str, Progress>::new();
        let mut topics = BTreeSet::new();
        for cycle in self.cycles.iter().rev() {
            let Some(round) = &cycle.agenda else {
                return false;
            };
            if round
                .opened
                .len()
                .saturating_add(round.merged as usize + round.dismissed as usize)
                > MAX_QUESTIONS
                || (cycle.reason != Reason::Completed
                    && (!round.opened.is_empty() || round.merged > 0 || round.dismissed > 0))
                || round.decisions.len() > MAX_AGENDA_VOTES
            {
                return false;
            }
            // Work precedes the report and decisions for the next cycle.
            if let Some(receipt) = &cycle.exploration {
                let Some(id) = receipt.issue.as_deref() else {
                    return false;
                };
                if let Some(p) = history.get_mut(id) {
                    let slot = p.issue.slot(state, self, cycle.number, p.probes);
                    if !p.issue.scoped(&state.policy, self, cycle.number)
                        || !p.active
                        || p.done
                        || cycle.number > p.until
                        || p.issue.domains[slot] != receipt.domain
                        || !p
                            .issue
                            .anchors
                            .iter()
                            .all(|a| a.valid(&state.policy, receipt.started))
                        || !(p.issue.anchors[slot] == receipt.seed
                            || p.issue.supplemental(&receipt.seed))
                    {
                        return false;
                    }
                    p.probes += 1;
                    p.done = receipt.verified_key().is_some() || p.probes >= probe_limit(state);
                } else if !evicted(cycle, id) {
                    return false;
                }
            }
            let roster = cycle
                .governance
                .as_ref()
                .map_or(state.policy.scouts.as_slice(), |g| g.before.active());
            for issue in &round.opened {
                if !issue.request.valid()
                    || !issue.scoped(&state.policy, self, cycle.number)
                    || !issue.valid_identity(state, cycle.number)
                    || (issue.automatic && !policy.auto_start)
                    || !issue.request.keys.iter().any(|k| cycle.changed.contains(k))
                    || issue.domains[0] == issue.domains[1]
                    || !issue
                        .domains
                        .iter()
                        .all(|d| roster.iter().any(|s| s.domain == *d))
                    || issue.anchors.iter().zip(&issue.request.keys).any(|(a, k)| {
                        &a.key != k || a.shared() || !a.valid(&state.policy, cycle.finished)
                    })
                    || issue.anchors[0].topic_id() == issue.anchors[1].topic_id()
                    || !topics.insert(issue.topics())
                {
                    return false;
                }
                history.insert(
                    &issue.id,
                    Progress {
                        issue,
                        born: cycle.number,
                        until: cycle.number.saturating_add(lifetime),
                        active: false,
                        done: false,
                        probes: 0,
                    },
                );
            }
            for (id, decision) in &round.decisions {
                if let Some(p) = history.get_mut(id.as_str()) {
                    if p.done
                        || cycle.number >= p.until
                        || !p
                            .issue
                            .scoped(&state.policy, self, cycle.number.saturating_add(1))
                    {
                        return false;
                    }
                    match decision {
                        Decision::Automatic
                            if !p.active && p.issue.automatic && cycle.number == p.born =>
                        {
                            p.active = true
                        }
                        Decision::Approved if !p.active => p.active = true,
                        Decision::Rejected if !p.active => p.done = true,
                        Decision::Stopped if p.active => p.done = true,
                        _ => return false,
                    }
                } else if !evicted(cycle, id) {
                    return false;
                }
            }
        }
        true
    }
}

struct Progress<'a> {
    issue: &'a Issue,
    born: u64,
    until: u64,
    active: bool,
    done: bool,
    probes: u32,
}
