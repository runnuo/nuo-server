//! Rebuild the shared view in claim order. Network response order never
//! determines the winner of a tie or which evidence is sent to a reviewer.
#[path = "reliability.rs"]
pub(super) mod reliability;
#[path = "sources.rs"]
pub(super) mod sources;

use super::{Reply, Turn, Work, patrol::Archive};
use crate::schedules::{
    ledger::Outcome,
    tracking::{self, Finding, Priority},
};
use jiff::Timestamp;
use nuo_persistence::config::Patrol;
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet},
};

#[derive(Serialize)]
struct Claim {
    #[serde(skip)]
    survey: bool,
    #[serde(skip)]
    finished: Timestamp,
    domain: String,
    finding: Finding,
}

#[derive(Serialize)]
pub(super) struct Check {
    #[serde(skip)]
    finished: Timestamp,
    outcome: Outcome,
    result: Option<Finding>,
}

#[derive(Default, Serialize)]
pub(super) struct Subject {
    claims: Vec<Claim>,
    #[serde(skip)]
    citation: Option<usize>,
    nominations: BTreeMap<String, usize>,
    follow_up: Option<Check>,
    pub review: Option<Check>,
    #[serde(skip_serializing_if = "Option::is_none")]
    prior: Option<Finding>,
    #[serde(skip_serializing_if = "Option::is_none")]
    unresolved: Option<[Finding; 2]>,
    #[serde(skip)]
    last_checked: Option<Timestamp>,
    #[serde(skip)]
    owner_challenge: bool,
    #[serde(skip)]
    weight: i32,
}

impl Subject {
    pub(super) fn supporters(&self, item: &Finding) -> BTreeSet<String> {
        self.matching_domains(item, false)
    }

    pub(super) fn survey_supporters(&self, item: &Finding) -> BTreeSet<String> {
        self.matching_domains(item, true)
    }

    fn matching_domains(&self, item: &Finding, surveys_only: bool) -> BTreeSet<String> {
        self.claims
            .iter()
            .filter(|c| !surveys_only || c.survey)
            .filter(|c| c.finding.summary == item.summary && c.finding.url == item.url)
            .map(|c| c.domain.clone())
            .collect()
    }

    pub(super) fn opposing_pair(&self) -> Option<[Finding; 2]> {
        let first = &self.claims.first()?.finding;
        let second = self
            .claims
            .iter()
            .map(|c| &c.finding)
            .chain(&self.prior)
            .find(|f| f.summary != first.summary)?;
        Some([first.clone(), second.clone()])
    }

    fn needs_review(&self) -> bool {
        self.prior.is_some() || self.unresolved.is_some() || self.disagreement()
    }

    fn disagreement(&self) -> bool {
        self.claims
            .windows(2)
            .any(|pair| pair[0].finding.summary != pair[1].finding.summary)
    }

    // A single survey can challenge a previously accepted fact even when
    // no other domain reports this key in the current cycle.
    pub(super) fn disputed(&self) -> bool {
        self.owner_challenge
            || self.unresolved.is_some()
            || self.disagreement()
            || self.prior.as_ref().is_some_and(|prior| {
                self.claims
                    .iter()
                    .any(|c| c.finding.summary != prior.summary)
            })
    }

    fn status(&self) -> &'static str {
        if self.review.as_ref().is_some_and(|r| r.result.is_some()) {
            "resolved"
        } else if self.disputed() {
            "disputed"
        } else if self.prior.is_some() {
            "awaiting_recheck"
        } else if self
            .claims
            .iter()
            .map(|c| &c.domain)
            .collect::<BTreeSet<_>>()
            .len()
            > 1
        {
            "corroborated"
        } else {
            "reported"
        }
    }

    // Select only from this cycle. An unchanged, freshly reported source
    // stays primary even if another scout changes its urgency estimate.
    // On a new subject or a missing source, prefer higher priority, more
    // initial surveys and then a deterministic URL. Review always wins.
    fn select_citation(&mut self, previous: Option<&Finding>) {
        if self.needs_review() {
            return;
        }
        let mut counts = BTreeMap::new();
        for c in self.claims.iter().filter(|c| c.survey) {
            *counts.entry(&c.finding.url).or_insert(0usize) += 1;
        }
        self.citation = self
            .claims
            .iter()
            .enumerate()
            .filter(|(_, c)| c.survey)
            .min_by_key(|(_, c)| {
                let f = &c.finding;
                let keep = previous.is_some_and(|old| old.summary == f.summary && old.url == f.url);
                (
                    !keep,
                    Reverse(rank(f.priority)),
                    Reverse(counts[&f.url]),
                    &f.url,
                )
            })
            .map(|(i, _)| i);
    }

    pub(super) fn accepted(&self) -> Option<&Finding> {
        if self.needs_review() {
            return self.review.as_ref()?.result.as_ref();
        }
        if let Some(i) = self.citation {
            return Some(&self.claims[i].finding);
        }
        self.claims
            .iter()
            .map(|c| &c.finding)
            .max_by_key(|f| rank(f.priority))
    }

    pub(super) fn reviewed(&self, item: &Finding) -> bool {
        self.review.as_ref().is_some_and(|check| {
            check.outcome == Outcome::Succeeded && check.result.as_ref() == Some(item)
        })
    }

    pub(super) fn evidence_time(&self) -> Option<Timestamp> {
        if let Some(check) = &self.review {
            return Some(check.finished);
        }
        let accepted = self.accepted();
        self.claims
            .iter()
            .filter(|c| accepted.is_none_or(|item| c.finding == *item))
            .map(|c| c.finished)
            .max()
    }

    fn priority(&self) -> u8 {
        self.claims
            .iter()
            .map(|c| rank(c.finding.priority))
            .chain(self.prior.iter().map(|f| rank(f.priority)))
            .chain(self.unresolved.iter().flatten().map(|f| rank(f.priority)))
            .max()
            .unwrap_or_default()
    }

    fn candidate(
        &self,
        key: &str,
        load: &BTreeMap<String, usize>,
        scores: &BTreeMap<String, u32>,
        setbacks: &BTreeMap<String, u32>,
    ) -> Option<Work> {
        // A disagreement supersedes every ordinary nomination for this key.
        // A failed or inconclusive check is still a spent claim.
        if self.needs_review() {
            return self
                .review
                .is_none()
                .then(|| Work::Verify { key: key.into() });
        }
        if self.follow_up.is_some() {
            return None;
        }
        let (domain, _) = self.nominations.iter().min_by_key(|(domain, votes)| {
            (
                Reverse(**votes),
                load.get(*domain).copied().unwrap_or_default(),
                setbacks.get(*domain).copied().unwrap_or_default(),
                Reverse(scores.get(*domain).copied().unwrap_or_default()),
                *domain,
            )
        })?;
        Some(Work::Follow {
            key: key.into(),
            domain: domain.clone(),
        })
    }
}

fn rank(priority: Priority) -> u8 {
    match priority {
        Priority::High => 2,
        Priority::Normal => 1,
        Priority::Low => 0,
    }
}

#[derive(Default)]
pub(super) struct Board {
    pub(super) planning: bool,
    pub(super) dismissed_leads: BTreeMap<String, usize>,
    waiting: BTreeMap<String, usize>,
    pub subjects: BTreeMap<String, Subject>,
    scores: BTreeMap<String, u32>,
    setbacks: BTreeMap<String, u32>,
    load: BTreeMap<String, usize>,
    coverage: BTreeMap<String, Outcome>,
}

impl Board {
    pub(super) fn sources(&self) -> Value {
        sources::view(self)
    }

    pub fn from_turns(turns: &[Turn]) -> Self {
        let mut board = Self::default();
        for (index, turn) in turns.iter().enumerate() {
            let Some(done) = &turn.settled else { continue };
            match &turn.work {
                Work::Survey { domain } => {
                    board.coverage.insert(domain.clone(), done.outcome);
                    if let Some(Reply::Survey { findings, leads }) = &done.reply {
                        for item in findings {
                            board.add(domain, item, done.finished, true);
                        }
                        for lead in leads {
                            // Never let an unrelated nomination borrow another
                            // domain's evidence, regardless of dispatch order.
                            if !findings.iter().any(|f| f.key == lead.key) {
                                *board.dismissed_leads.entry(domain.clone()).or_default() += 1;
                                continue;
                            }
                            if let Some(entry) = board.subjects.get_mut(&lead.key) {
                                *entry.nominations.entry(lead.domain.clone()).or_default() += 1;
                            }
                        }
                    }
                }
                Work::Follow { key, .. } | Work::Verify { key } => {
                    let result = match &done.reply {
                        Some(Reply::Check { findings }) => findings.first().cloned(),
                        _ => None,
                    };
                    let check = Check {
                        finished: done.finished,
                        outcome: done.outcome,
                        result,
                    };
                    if let Work::Follow { domain, .. } = &turn.work {
                        if let Some(finding) = &check.result {
                            board.add(domain, finding, done.finished, false);
                        }
                        if let Some(entry) = board.subjects.get_mut(key) {
                            entry.follow_up = Some(check);
                        }
                    } else {
                        board.subjects.entry(key.clone()).or_default().review = Some(check);
                    }
                }
                Work::Explore { .. } => {}
                Work::VerifyDiscovery { .. } => {
                    // A proposed observation has no effect on the board until
                    // its distinct reviewer confirms the exact statement.
                    if let Some((domain, f, verified_at)) =
                        super::exploration::confirmed(&turns[..=index])
                    {
                        board.add(domain, f, verified_at, false);
                        board.subjects.entry(f.key.clone()).or_default().review = Some(Check {
                            finished: done.finished,
                            outcome: done.outcome,
                            result: Some(f.clone()),
                        });
                    }
                }
                Work::Synthesize => {}
            }
            if let Some(domain) = turn.work.domain() {
                *board.load.entry(domain.to_string()).or_default() += 1;
            }
        }
        board
    }

    /// Only stale or challenged subjects require historical evidence. A
    /// current survey cannot renew a stale fact without independent review.
    pub fn apply_history(&mut self, history: &Archive, patrol: Patrol, start: Timestamp) {
        self.scores.clone_from(&history.domain_scores);
        if patrol.planning.is_some() {
            self.planning = true;
            self.waiting = history.waiting_for_review();
            self.setbacks = history
                .recent_quality()
                .into_iter()
                .map(|(d, q)| (d, q.setbacks()))
                .collect();
        }
        for (key, dispute) in &history.disputes {
            let entry = self.subjects.entry(key.clone()).or_default();
            entry.unresolved = Some(dispute.claims.clone());
            entry.last_checked = dispute.checked_at;
        }
        for (key, fact) in &history.knowledge {
            let challenged = self.subjects.get(key).is_some_and(|entry| {
                entry
                    .claims
                    .iter()
                    .any(|claim| claim.finding.summary != fact.current.summary)
            });
            let owner_challenge = history.challenged(key);
            if owner_challenge || challenged || fact.expired(start, patrol.recheck_after_secs) {
                let entry = self.subjects.entry(key.clone()).or_default();
                entry.owner_challenge = owner_challenge;
                entry.prior = Some(fact.current.clone());
                entry.last_checked = Some(fact.checked_at);
            }
        }
        if history.stable_citations {
            for (key, subject) in &mut self.subjects {
                subject.select_citation(history.knowledge.get(key).map(|f| &f.current));
                // Only discretionary follow-ups compete on learned value.
                // Review priority and the selected citation are independent.
                if !subject.needs_review()
                    && !subject.nominations.is_empty()
                    && let Some(f) = subject.accepted()
                {
                    subject.weight = history.research_weight(f, start, patrol.recheck_after_secs);
                }
            }
        }
    }

    fn add(&mut self, domain: &str, item: &Finding, finished: Timestamp, survey: bool) {
        self.subjects
            .entry(item.key.clone())
            .or_default()
            .claims
            .push(Claim {
                survey,
                finished,
                domain: domain.into(),
                finding: item.clone(),
            });
    }

    pub fn pending(&self) -> Vec<Work> {
        let mut candidates: Vec<_> = self
            .subjects
            .iter()
            .filter_map(|(key, entry)| {
                let work = entry.candidate(key, &self.load, &self.scores, &self.setbacks)?;
                let order = (
                    Reverse(entry.needs_review()),
                    Reverse(self.waiting.get(key).copied().unwrap_or_default()),
                    Reverse(entry.owner_challenge),
                    Reverse(entry.disagreement()),
                    entry.last_checked,
                    Reverse(entry.weight),
                    Reverse(entry.priority()),
                    Reverse(entry.nominations.values().sum::<usize>()),
                    Reverse(
                        work.domain()
                            .and_then(|d| self.scores.get(d))
                            .copied()
                            .unwrap_or_default(),
                    ),
                    key,
                );
                Some((order, work))
            })
            .collect();
        candidates.sort_by_key(|(order, _)| *order);
        candidates.into_iter().map(|(_, work)| work).collect()
    }

    pub fn evidence(&self, key: &str) -> Result<Vec<Finding>, String> {
        let entry = self.subjects.get(key).ok_or("missing team subject")?;
        let mut evidence: Vec<_> = entry.prior.iter().cloned().collect();
        for old in entry.unresolved.iter().flatten() {
            if !evidence.contains(old) {
                evidence.push(old.clone());
            }
        }
        for claim in &entry.claims {
            if !evidence.contains(&claim.finding) {
                evidence.push(claim.finding.clone());
            }
        }
        Ok(evidence)
    }

    // Include alternate and dissenting citations when testing novelty.
    pub(super) fn observations(&self) -> impl Iterator<Item = &Finding> {
        self.subjects.values().flat_map(|s| {
            s.claims
                .iter()
                .map(|c| &c.finding)
                .chain(s.review.iter().filter_map(|r| r.result.as_ref()))
                .chain(s.unresolved.iter().flatten())
        })
    }

    pub fn len(&self) -> usize {
        self.subjects.len()
    }

    pub fn view(&self) -> Value {
        let mut subjects = json!({});
        for (key, entry) in &self.subjects {
            let mut item = json!(entry);
            item["status"] = json!(entry.status());
            if entry.owner_challenge {
                item["owner_challenge"] = json!(true);
            }
            if entry.weight != 0 {
                item["adjustment"] = json!(entry.weight);
            }
            item["conclusion"] = json!(entry.accepted());
            subjects[key] = item;
        }
        subjects
    }

    // The ordinary change stream and inbox have a smaller contract than
    // the owner-visible board. Never route a disputed claim to a follower.
    pub fn digest(&self) -> Vec<Finding> {
        Self::bounded(
            self.subjects
                .values()
                .filter_map(Subject::accepted)
                .collect(),
        )
    }
    pub fn bounded(accepted: Vec<&Finding>) -> Vec<Finding> {
        Self::bounded_with_preference(accepted, &[])
    }

    pub(super) fn bounded_with_preference(
        mut accepted: Vec<&Finding>,
        preferred: &[String],
    ) -> Vec<Finding> {
        accepted.sort_by_key(|item| {
            (
                !preferred.contains(&item.key),
                Reverse(rank(item.priority)),
                &item.key,
            )
        });
        let mut digest = Vec::new();
        for item in accepted {
            if digest.len() == tracking::MAX_BATCH {
                break;
            }
            digest.push(item.clone());
            if tracking::encoded_changes(&digest).is_err() {
                digest.pop();
            }
        }
        digest
    }

    /// Keep every status, even if the underlying evidence does not fit the
    /// report context. Include opposing claims together or omit the pair.
    pub fn brief(&self) -> String {
        self.brief_with_keys().0
    }

    /// Return the exact accepted subjects visible to the reporter. Neither
    /// a status row alone nor a visible disagreement can justify a proposal.
    pub(super) fn brief_with_keys(&self) -> (String, BTreeSet<String>) {
        const LIMIT: usize = 32 * 1024;
        let mut visible = BTreeSet::new();
        let mut subjects = json!({});
        let check = |c: &Check| json!({"outcome":c.outcome,"returned_finding":c.result.is_some()});
        for (key, item) in &self.subjects {
            subjects[key] = json!({
                "status":item.status(),
                "domains":item.claims.iter().map(|c|&c.domain).collect::<BTreeSet<_>>(),
                "follow_up":item.follow_up.as_ref().map(check),
                "review":item.review.as_ref().map(check),
                "evidence_omitted":true, "evidence":null,
            });
        }
        let deferred: Vec<_> = self
            .pending()
            .into_iter()
            .filter_map(|w| w.key().map(str::to_owned))
            .collect();
        let mut brief = json!({"coverage":self.coverage,"subjects":subjects,"deferred":deferred});
        // A patrol can carry 64 stale keys and 24 unresolved disputes
        // alongside 24 fresh subjects. Avoid
        // repeating long keys in a separate deferred list on crowded boards.
        if brief.to_string().len() > LIMIT {
            let mut compact = json!({});
            for (key, item) in &self.subjects {
                compact[key] = json!({
                    "status":item.status(),
                    "deferred":item.candidate(key, &self.load, &self.scores, &self.setbacks).is_some(),
                    "evidence_omitted":true,
                    "evidence":null
                });
            }
            brief = json!({"coverage":self.coverage,"subjects":compact});
        }
        let mut remaining = LIMIT.saturating_sub(brief.to_string().len());
        let mut entries: Vec<_> = self.subjects.iter().collect();
        entries.sort_by_key(|(key, item)| {
            (
                !item.disagreement(),
                item.claims.is_empty() && item.review.is_none(),
                Reverse(item.priority()),
                *key,
            )
        });
        for &(key, item) in &entries {
            let conclusion = item.accepted();
            let data = if let Some(finding) = conclusion {
                let mut accepted = json!({"conclusion":finding});
                if self.planning {
                    accepted["supporters"] = json!(item.supporters(finding));
                }
                if let Some(prior) = &item.prior {
                    accepted["historical"] = json!(prior);
                }
                accepted
            } else if item.disagreement() {
                let mut distinct = BTreeSet::new();
                let opposing: Vec<_> = item
                    .claims
                    .iter()
                    .filter(|c| distinct.insert(&c.finding.summary))
                    .take(2)
                    .collect();
                json!({"conflicting_claims":opposing})
            } else if let Some(pair) = &item.unresolved {
                json!({"historical_dispute":pair,"current_claim":item.claims.first()})
            } else {
                json!({"prior_unverified":item.prior,"current_claim":item.claims.first()})
            };
            // Charge the full evidence, leaving the bytes for null as margin.
            let cost = data.to_string().replace('<', "\\u003c").len();
            if cost <= remaining {
                remaining -= cost;
                let subject = &mut brief["subjects"][key];
                subject["evidence_omitted"] = json!(false);
                subject["evidence"] = data;
                if conclusion.is_some() {
                    visible.insert(key.clone());
                }
            }
        }
        // Give conclusions and opposing pairs first claim on the budget.
        // A long alternate URL must never displace a subject or affect
        // which keys can authorize planning decisions.
        for (key, item) in entries {
            if !visible.contains(key) {
                continue;
            }
            let Some(finding) = item.accepted() else {
                continue;
            };
            let mut citations = BTreeMap::<&str, BTreeSet<&str>>::new();
            for claim in &item.claims {
                if claim.survey
                    && claim.finding.summary == finding.summary
                    && claim.finding.url != finding.url
                {
                    citations
                        .entry(&claim.finding.url)
                        .or_default()
                        .insert(&claim.domain);
                }
            }
            if citations.is_empty() {
                continue;
            }
            let citations = json!(citations);
            let cost = r#","additional_citations":"#.len()
                + citations.to_string().replace('<', "\\u003c").len();
            // Include the whole group or leave it out to avoid presenting
            // one alternate source as the only other report.
            if cost <= remaining {
                remaining -= cost;
                brief["subjects"][key]["evidence"]["additional_citations"] = citations;
            }
        }
        (brief.to_string(), visible)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn additional_citations_preserve_exact_support_and_exclude_follow_ups() {
        let mut board = Board {
            planning: true,
            ..Default::default()
        };
        let now = Timestamp::from_second(123).unwrap();
        let mut item = Finding {
            key: "edition".into(),
            summary: "matching".into(),
            url: "https://blog.example/".into(),
            priority: Priority::High,
        };
        board.add("announcement", &item, now, true);
        item.priority = Priority::Normal;
        item.url = "https://guide.example/".into();
        board.add("guide", &item, now, true);
        board.add("packaging", &item, now, true);
        item.url = "https://echo.example/".into();
        board.add("follow", &item, now, false);
        let brief: Value = serde_json::from_str(&board.brief()).unwrap();
        let evidence = &brief["subjects"]["edition"]["evidence"];
        assert_eq!(evidence["supporters"], json!(["announcement"]));
        assert_eq!(
            evidence["additional_citations"],
            json!({"https://guide.example/":["guide","packaging"]})
        );
        assert!(!brief.to_string().contains("echo.example"));
        item.summary = "conflicting".into();
        board.add("other", &item, now, true);
        assert!(!board.brief().contains("additional_citations"));
    }

    #[test]
    fn brief_keys_match_visible_conclusions_under_evidence_pressure() {
        let mut board = Board::default();
        let finished = Timestamp::from_second(123).unwrap();
        for i in 0..8 {
            let finding = Finding {
                key: format!("item-{i}"),
                summary: "<".repeat(768),
                url: format!("https://example.org/{}", "x".repeat(2028)),
                priority: Priority::Normal,
            };
            board.add(&format!("scout-{i}"), &finding, finished, true);
        }
        for (domain, summary) in [("scout-0", "first"), ("scout-1", "second")] {
            let finding = Finding {
                key: "dispute".into(),
                summary: summary.into(),
                url: "https://example.org/claim".into(),
                priority: Priority::High,
            };
            board.add(domain, &finding, finished, true);
        }

        for planning in [false, true] {
            board.planning = planning;
            let (brief, keys) = board.brief_with_keys();
            assert_eq!(brief, board.brief());
            assert!(brief.replace('<', "\\u003c").len() <= 32 * 1024);
            let data: Value = serde_json::from_str(&brief).unwrap();
            let subjects = data["subjects"].as_object().unwrap();
            assert_eq!(subjects["dispute"]["evidence_omitted"], false);
            let mut expected = BTreeSet::new();
            for (key, item) in subjects {
                if item["evidence_omitted"] == false && item["evidence"]["conclusion"].is_object() {
                    expected.insert(key.clone());
                    assert_eq!(item["evidence"]["supporters"].is_array(), planning);
                }
            }
            assert!(!expected.is_empty() && expected.len() < 8);
            assert_eq!(keys, expected);
        }
    }
}
