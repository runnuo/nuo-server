//! A question is an invitation to spend an existing exploration slot.
//! The retained cycles contain its supporting observations, owner decisions
//! and charged probes. There is no independently mutable backlog.
use super::super::{
    Decisions, Reply, Work,
    board::reliability::host_id,
    contract,
    exploration::{self, Seed, digest},
    proposals::{MAX_QUESTIONS, Question},
    sharing,
};
use super::{Archive, Board, Finding, Reason, Record, State};
use crate::schedules::{
    ledger::Outcome,
    signals::{AgendaAction, AgendaVotes, MAX_AGENDA_VOTES, Rating, read_decisions},
};
use jiff::Timestamp;
use nuo_persistence::config::{Config, Notify, Schedule};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet},
};

#[path = "agenda_history.rs"]
mod history;
#[path = "strategy.rs"]
mod strategy;
pub(super) use strategy::Charge;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Round {
    opened: Vec<Issue>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    strategy: Option<strategy::Review>,
    merged: u8,
    dismissed: u8,
    // Sealed when the *following* cycle claims its first survey.
    #[serde(deserialize_with = "read_decisions::<_, _, MAX_AGENDA_VOTES>")]
    decisions: BTreeMap<String, Decision>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Issue {
    id: String,
    request: Question,
    anchors: [Seed; 2],
    domains: [String; 2],
    automatic: bool,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case", try_from = "String")]
enum Decision {
    Approved,
    Automatic,
    Rejected,
    Stopped,
}

impl TryFrom<String> for Decision {
    type Error = &'static str;
    fn try_from(value: String) -> Result<Self, Self::Error> {
        match value.as_str() {
            "approved" => Ok(Self::Approved),
            "automatic" => Ok(Self::Automatic),
            "rejected" => Ok(Self::Rejected),
            "stopped" => Ok(Self::Stopped),
            _ => Err("invalid agenda decision"),
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Status {
    Proposed,
    Active,
    Deprioritized,
    Resolved,
    Exhausted,
    Expired,
    Invalidated,
    Superseded,
    BudgetSpent,
    Blocked,
    Rejected,
    Stopped,
}

impl Issue {
    fn slot(&self, state: &State, archive: &Archive, cycle: u64, probes: u32) -> usize {
        // Keep anchors in canonical key order. Let the owner of the milestone
        // lead, then alternate the two survey domains on retries.
        let first = usize::from(
            self.request
                .milestone
                .as_ref()
                .and_then(|id| archive.milestone_at(&state.policy, id, cycle))
                .is_some_and(|m| self.domains[1] == m.domain),
        );
        (first + probes as usize) % 2
    }

    fn valid_identity(&self, state: &State, born: u64) -> bool {
        // v1 references include the notification preference at proposal time.
        // That preference can change without changing the plan. Preserve
        // pending decisions and old IDs across a live configuration reload.
        [Notify::All, Notify::High, Notify::Off]
            .into_iter()
            .any(|notify| self.identity(state, born, notify) == self.id)
    }

    fn identity(&self, state: &State, born: u64, notify: Notify) -> String {
        digest(
            &json!([
                "agenda-v1",
                state.objective_sha256,
                state.max_runs,
                notify,
                state.policy,
                born,
                self.request,
                self.anchors,
                self.domains,
                self.automatic
            ])
            .to_string(),
        )
    }

    // Different owner objectives can legitimately require different
    // answers from the same pair. Within a milestone, wording and key
    // aliases never create another probe allowance.
    fn topics(&self) -> (Option<&str>, [&str; 2]) {
        let mut pair = self.anchors.each_ref().map(Seed::topic_id);
        pair.sort_unstable();
        (self.request.milestone.as_deref(), pair)
    }

    fn relation(&self, seed: &Seed) -> Option<&'static str> {
        let anchor = self
            .anchors
            .iter()
            .find(|a| a.topic_id() == seed.topic_id())?;
        Some(if anchor.same_page(seed) {
            "duplicate"
        } else {
            "complementary"
        })
    }

    fn supplemental(&self, seed: &Seed) -> bool {
        seed.shared()
            && self.relation(seed) == Some("complementary")
            && self
                .anchors
                .iter()
                .all(|a| a.key != seed.key && !a.same_page(seed))
    }

    fn matches_board(&self, board: &Board) -> bool {
        self.anchors.iter().all(|a| {
            board.subjects.get(&a.key).is_none_or(|s| {
                s.review.is_none()
                    && !s.disputed()
                    && s.accepted().is_some_and(|f| Seed::local(f, a.at()) == *a)
            })
        })
    }
}

struct Item<'a> {
    issue: &'a Issue,
    born: u64,
    probes: u32,
    decision: Option<Decision>,
    status: Status,
    result: Option<&'a str>,
}

impl Item<'_> {
    fn authorized(&self) -> bool {
        matches!(self.status, Status::Active | Status::Deprioritized)
    }
    fn actionable(&self) -> bool {
        matches!(self.status, Status::Proposed | Status::Blocked) || self.authorized()
    }

    fn reference(&self, row: &Record, cycle: &super::Cycle) -> String {
        digest(
            &json!([
                "agenda-decision-v1",
                row.id,
                row.session,
                row.role,
                row.at,
                row.every_secs,
                self.issue.id,
                cycle.number,
                cycle.last_attempt,
                cycle.finished
            ])
            .to_string(),
        )
    }

    fn next_decision(&self, action: Option<AgendaAction>, count: u64) -> Option<Decision> {
        match action {
            Some(AgendaAction::Approve) if self.status == Status::Proposed => {
                Some(Decision::Approved)
            }
            Some(AgendaAction::Reject) if self.actionable() && self.decision.is_none() => {
                Some(Decision::Rejected)
            }
            // Temporarily losing a domain or receiving negative feedback
            // must never cancel a stop instruction from the owner.
            Some(AgendaAction::Stop) if self.actionable() && self.decision.is_some() => {
                Some(Decision::Stopped)
            }
            None if self.status == Status::Proposed
                && self.born == count
                && self.issue.automatic =>
            {
                Some(Decision::Automatic)
            }
            _ => None,
        }
    }

    fn view(&self) -> Value {
        let mut value = json!({"id":self.issue.id,"question":self.issue.request.question,"keys":self.issue.request.keys,
            "domains":self.issue.domains,"born":self.born,"probes":self.probes,"status":self.status,
            "decision":self.decision,"result":self.result,"automatic":self.issue.automatic});
        if let Some(m) = &self.issue.request.milestone {
            value["milestone"] = json!(m);
        }
        value
    }
}

impl Archive {
    fn issues(&self) -> impl Iterator<Item = (u64, &Issue)> {
        self.cycles
            .iter()
            .filter_map(|c| Some((c.number, c.agenda.as_ref()?)))
            .flat_map(|(n, r)| r.opened.iter().map(move |i| (n, i)))
    }

    pub(super) fn evidence_pair(
        &self,
        state: &State,
        board: &Board,
        visible: &BTreeSet<String>,
        keys: &[String; 2],
        at: Timestamp,
        covers: impl Fn(&str, &str) -> bool,
    ) -> Option<([Seed; 2], [String; 2], bool)> {
        let anchor = |key: &String| {
            let subject = board.subjects.get(key)?;
            let finding = subject.accepted()?;
            let fact = self.knowledge.get(key)?;
            let seed = Seed::local(finding, fact.verified_at);
            (visible.contains(key)
                && !subject.disputed()
                && !fact.needs_review
                && seed == Seed::local(&fact.current, fact.verified_at)
                && seed.valid(&state.policy, at))
            .then(|| {
                (
                    seed,
                    subject.survey_supporters(finding),
                    host_id(&finding.url),
                )
            })
        };
        let [left, right] = keys;
        let (a, x, h1) = anchor(left)?;
        let (b, y, h2) = anchor(right)?;
        if a.topic_id() == b.topic_id() {
            return None;
        }
        let domains = x.iter().find_map(|first| {
            y.iter()
                .find(|s| *s != first && covers(first, s))
                .map(|second| [first.clone(), second.clone()])
        })?;
        let corroborated = h1.is_some() && h2.is_some() && h1 != h2 && (x.len() > 1 || y.len() > 1);
        Some(([a, b], domains, corroborated))
    }

    fn candidate(
        &self,
        state: &State,
        board: &Board,
        visible: &BTreeSet<String>,
        request: &Question,
        at: Timestamp,
    ) -> Option<Issue> {
        let target = request.target(&state.policy, self);
        if let (Some(policy), Some(m)) = (&state.policy.strategy, target)
            && !self.accepts(state, policy, m, at)
        {
            return None;
        }
        let (anchors, domains, corroborated) =
            self.evidence_pair(state, board, visible, &request.keys, at, |left, right| {
                target.is_none_or(|m| m.domain == left || m.domain == right)
            })?;
        let automatic = state.policy.agenda?.auto_start
            && corroborated
            && board.dismissed_leads.is_empty()
            && board
                .subjects
                .values()
                .all(|s| s.accepted().is_some() && !s.disputed())
            && state.turns.iter().all(|t| {
                t.settled
                    .as_ref()
                    .is_some_and(|s| s.outcome == Outcome::Succeeded)
            });
        let mut issue = Issue {
            id: String::new(),
            request: request.clone(),
            anchors,
            domains,
            automatic,
        };
        issue.id = issue.identity(state, self.count() + 1, state.notify);
        Some(issue)
    }

    pub(super) fn propose(
        &self,
        state: &State,
        board: &Board,
        changes: &[Finding],
        reason: Reason,
        finished: Timestamp,
    ) -> Option<Round> {
        state.policy.agenda?;
        let mut round = Round::default();
        if reason != Reason::Completed {
            return Some(round);
        }
        let Some(Reply::Report { agenda, .. }) = state
            .turns
            .last()
            .and_then(|t| t.settled.as_ref())
            .and_then(|s| s.reply.as_ref())
        else {
            return Some(round);
        };
        if agenda.is_empty() {
            return Some(round);
        }
        if state.policy.strategy.as_ref().is_some_and(|p| {
            self.strategy_limit(
                state,
                p,
                self.investments.len() as u32,
                state.offset() + state.turns.len() as u64,
            )
            .is_some()
        }) {
            round.dismissed = agenda.len() as u8;
            return Some(round);
        }
        let visible = board.brief_with_keys().1;
        let occupied = self
            .items(state, finished)
            .iter()
            .filter(|i| i.actionable())
            .count();
        for request in agenda {
            let Some(issue) = self.candidate(state, board, &visible, request, finished) else {
                round.dismissed += 1;
                continue;
            };
            if self
                .issues()
                .map(|(_, i)| i)
                .chain(&round.opened)
                .any(|i| i.topics() == issue.topics())
            {
                round.merged += 1;
            } else if occupied + round.opened.len() >= MAX_AGENDA_VOTES
                || !changes.iter().any(|f| request.keys.contains(&f.key))
            {
                round.dismissed += 1;
            } else {
                round.opened.push(issue);
            }
        }
        Some(round)
    }

    pub(super) fn seal_agenda(
        &mut self,
        row: &Record,
        state: &State,
        votes: &AgendaVotes,
        now: Timestamp,
    ) {
        let Some(latest) = self.cycles.front().filter(|c| c.agenda.is_some()) else {
            return;
        };
        let decisions = self
            .items(state, now)
            .iter()
            .filter_map(|item| {
                let action = votes.get(&item.reference(row, latest)).copied();
                Some((
                    item.issue.id.clone(),
                    item.next_decision(action, latest.number)?,
                ))
            })
            .collect();
        if let Some(round) = self.cycles.front_mut().and_then(|c| c.agenda.as_mut()) {
            round.decisions = decisions;
        }
    }

    pub(in crate::schedules::team) fn agenda_work(
        &self,
        state: &State,
        board: &Board,
        now: Timestamp,
        shared: &[Seed],
    ) -> Option<Work> {
        let item = self.select_issue(state, board, now)?;
        let issue = item.issue;
        let slot = issue.slot(state, self, u64::MAX, item.probes);
        let seed = shared
            .iter()
            .find(|s| {
                issue.supplemental(s)
                    && s.valid(&state.policy, now)
                    && !self
                        .knowledge
                        .values()
                        .map(|f| &f.current)
                        .chain(board.observations())
                        .any(|f| f.key == s.key || Seed::local(f, now).same_page(s))
            })
            .unwrap_or(&issue.anchors[slot]);
        Some(Work::Explore {
            domain: issue.domains[slot].clone(),
            seed: Box::new(seed.clone()),
            issue: Some(issue.id.clone()),
        })
    }

    fn select_issue(&self, state: &State, board: &Board, now: Timestamp) -> Option<Item<'_>> {
        let ttl = state.policy.patrol?.recheck_after_secs;
        self.items(state, now)
            .into_iter()
            .filter(|i| i.authorized() && i.issue.matches_board(board))
            .min_by_key(|i| {
                let weight: i32 = i
                    .issue
                    .anchors
                    .iter()
                    .map(|a| self.research_weight(&self.knowledge[&a.key].current, now, ttl))
                    .sum();
                (
                    self.allocation_rank(state, i),
                    i.probes,
                    Reverse(weight),
                    i.born,
                    &i.issue.id,
                )
            })
    }

    pub(in crate::schedules::team) fn question(&self, id: &str) -> Option<&Question> {
        self.issues()
            .find(|(_, i)| i.id == id)
            .map(|(_, i)| &i.request)
    }

    pub(in crate::schedules::team) fn agenda_prompt(
        &self,
        plan: &Schedule,
        domain: &str,
        id: &str,
        seed: &Seed,
        finding: &Finding,
    ) -> Result<(String, Option<Timestamp>), String> {
        let (_, issue) = self
            .issues()
            .find(|(_, i)| i.id == id)
            .ok_or("missing agenda question")?;
        let mut evidence = Vec::with_capacity(3);
        for a in &issue.anchors {
            evidence.push(
                self.knowledge
                    .get(&a.key)
                    .ok_or("missing agenda evidence")?
                    .current
                    .clone(),
            );
        }
        if seed.shared() {
            evidence.push(finding.clone());
        }
        let task = if let Some(m) = plan
            .team
            .as_ref()
            .and_then(|t| issue.request.target(t, self))
        {
            contract::investigate_milestone(
                &plan.prompt,
                domain,
                &issue.request.question,
                &evidence,
                &m.objective,
            )
        } else {
            contract::agenda_prompt(&plan.prompt, domain, &issue.request.question, &evidence)
        };
        Ok((task, issue.anchors.iter().map(Seed::at).min()))
    }

    pub(in crate::schedules::team) fn has_open_questions(
        &self,
        state: &State,
        now: Timestamp,
    ) -> bool {
        self.items(state, now).iter().any(Item::actionable)
    }

    pub(super) fn agenda_view(&self, state: &State, now: Timestamp) -> Value {
        json!({"policy":state.policy.agenda,"probe_limit":probe_limit(state),
            "items":self.items(state,now).iter().map(Item::view).collect::<Vec<_>>()})
    }

    /// Questions that a proposed split, merge or retirement would supersede.
    /// A temporarily blocked question can still resume until its goal changes.
    pub(super) fn affected_agenda(
        &self,
        state: &State,
        from: &[String],
        at: Timestamp,
    ) -> Vec<String> {
        if from.is_empty() {
            return Vec::new();
        }
        self.items(state, at)
            .into_iter()
            .filter(|item| item.actionable())
            .filter(|item| {
                item.issue
                    .request
                    .milestone
                    .as_ref()
                    .is_some_and(|m| from.contains(m))
            })
            .map(|item| item.issue.id.clone())
            .collect()
    }
}

fn probe_limit(state: &State) -> u32 {
    state.policy.agenda.map_or(0, |a| a.max_probes).min(
        state
            .policy
            .exploration
            .as_ref()
            .map_or(0, |e| e.idle_cycles),
    )
}

impl Record {
    #[cfg(test)]
    pub(in crate::schedules) fn agenda_review(
        &self,
        votes: &mut AgendaVotes,
        request: Option<(&str, AgendaAction)>,
        ratings: &crate::schedules::signals::Ratings,
    ) -> Result<Value, String> {
        let mut decisions = Decisions {
            agenda: votes.clone(),
            ratings: ratings.clone(),
            ..Default::default()
        };
        let view = self.agenda_review_with(&mut decisions, request)?;
        *votes = decisions.agenda;
        Ok(view)
    }

    pub(in crate::schedules) fn agenda_review_with(
        &self,
        decisions: &mut Decisions,
        request: Option<(&str, AgendaAction)>,
    ) -> Result<Value, String> {
        let state = self
            .team
            .as_ref()
            .filter(|s| s.policy.agenda.is_some())
            .ok_or("research agenda is not configured")?;
        let closed = state.closed();
        let open = closed.is_some() && self.next_due.is_some();
        if !open && request.is_some() {
            return Err("agenda decision window is closed".into());
        }
        let mut archive = closed
            .map(|(a, _)| a)
            .or_else(|| state.archive.clone())
            .ok_or("missing patrol archive")?;
        let mut items = Vec::new();
        let mut refs = BTreeSet::new();
        let mut matched = false;
        let now = Timestamp::now();
        let earliest = if open {
            self.next_due.unwrap_or(now).max(now)
        } else {
            now
        };
        if open {
            // Project the same decisions as rollover on this private copy.
            archive.seal_owner(self, state, decisions, earliest)?;
            archive.seal_revision(self, state, &decisions.strategy, earliest)?;
        } else {
            archive.project_verdicts(&decisions.verdicts);
        }
        let votes = &mut decisions.agenda;
        if let Some(latest) = archive.cycles.front() {
            for item in archive.items(state, earliest) {
                let mut value = item.view();
                let reference = item.reference(self, latest);
                if open && item.actionable() {
                    if let Some((_, action)) = request.filter(|(r, _)| *r == reference) {
                        matched = true;
                        if action == AgendaAction::Clear {
                            votes.remove(&reference);
                        } else if item.next_decision(Some(action), latest.number).is_some() {
                            votes.insert(reference.clone(), action);
                        } else {
                            return Err("invalid action for agenda status".into());
                        }
                    }
                    let pending = votes.get(&reference).copied();
                    value["reference"] = json!(reference);
                    value["pending"] = json!(pending);
                    value["will_start"] = json!(matches!(
                        item.next_decision(pending, latest.number),
                        Some(Decision::Automatic | Decision::Approved)
                    ));
                }
                // An owner can still clear a pending strategy change. Voting
                // on another question must preserve votes hidden by its preview.
                refs.insert(reference);
                items.push(value);
            }
        }
        if request.is_some() && !matched {
            return Err("unknown or stale agenda reference".into());
        }
        votes.retain(|r, _| refs.contains(r));
        let mut value = json!({"id":self.id,"attempt":self.attempts,"open":open,"policy":state.policy.agenda,"probe_limit":probe_limit(state),"items":items});
        if let Some(policy) = &state.policy.strategy {
            value["strategy"] = archive.strategy_view(state, policy, earliest);
        }
        Ok(value)
    }

    pub(in crate::schedules) fn agenda_comparison(
        &self,
        cfg: &Config,
        view: &mut Value,
        read: impl Fn(&str) -> Result<Record, String>,
    ) {
        let Some(target) = cfg.schedules.iter().find(|s| self.matches(s)) else {
            return;
        };
        let Some(source) = sharing::publisher(cfg, target) else {
            return;
        };
        let Ok(row) = read(&source.id) else { return };
        if !row.matches(source) || row.attempts == 0 {
            return;
        }
        let Some(state) = &self.team else { return };
        let now = Timestamp::now();
        let shared = exploration::exports(&row, now);
        let closed = state.closed();
        let Some(archive) = closed.as_ref().map(|(a, _)| a).or(state.archive.as_ref()) else {
            return;
        };
        for item in view["items"].as_array_mut().into_iter().flatten() {
            let Some((_, issue)) = archive.issues().find(|(_, i)| item["id"] == i.id) else {
                continue;
            };
            item["related"] = json!(
                shared
                    .iter()
                    .filter(|s| s.seed.valid(&state.policy, now))
                    .filter_map(|s| {
                        let relation = issue.relation(&s.seed)?;
                        Some(json!({"schedule":source.id,"key":s.seed.key,"relation":relation}))
                    })
                    .collect::<Vec<_>>()
            );
        }
    }
}
