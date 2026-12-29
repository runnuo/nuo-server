//! An optional pair of ordinary, metered claims. Only an independently
//! confirmed new subject joins the board. Topics are derived from evidence
//! and recent receipts, so there is no second queue or background writer.
use super::{Archive, Board, Finding, Record, Reply, State, Turn, Work};
use crate::schedules::ledger::Outcome;
use jiff::Timestamp;
use nuo_persistence::config::Team;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet},
};

pub(super) fn digest(s: &str) -> String {
    hex::encode(Sha256::digest(s.as_bytes()))
}
// URL fragments and the spelling of a DNS host or default port cannot
// create a new document. Preserve path case and query semantics.
fn resource(url: &str) -> String {
    let raw = url.split('#').next().unwrap_or(url);
    let Ok(uri) = raw.parse::<http::Uri>() else {
        return digest(raw);
    };
    let scheme = uri.scheme_str().unwrap_or_default();
    let Some(host) = super::board::sources::normalized_host(&uri) else {
        return digest(raw);
    };
    let port = uri
        .port_u16()
        .unwrap_or(if scheme == "https" { 443 } else { 80 });
    digest(&json!([scheme, host, port, uri.path(), uri.query()]).to_string())
}

pub(super) fn valid_digest(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Origin {
    schedule: String,
    attempt: u64,
    ttl: u32,
}

/// Shared text exists only in the dispatch. Replay needs the selected
/// subject, its provenance and equality checks against the proposed result.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Seed {
    pub(super) key: String,
    evidence_at: Timestamp,
    #[serde(rename = "summary_sha256")]
    topic: String,
    #[serde(rename = "url_sha256")]
    url: String,
    #[serde(rename = "resource_sha256")]
    resource: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    origin: Option<Origin>,
}

impl Seed {
    pub(super) fn shared(&self) -> bool {
        self.origin.is_some()
    }
    pub(super) fn at(&self) -> Timestamp {
        self.evidence_at
    }
    pub(super) fn topic_id(&self) -> &str {
        &self.topic
    }
    pub(super) fn same_page(&self, other: &Self) -> bool {
        self.resource == other.resource
    }

    pub(super) fn local(f: &Finding, evidence_at: Timestamp) -> Self {
        Self {
            evidence_at,
            key: f.key.clone(),
            topic: digest(&f.summary),
            url: digest(&f.url),
            resource: resource(&f.url),
            origin: None,
        }
    }

    // Check again after waiting for the child slot. Only a shared clue
    // requires a fresh read of the publisher and both schedules' grants.
    pub(crate) async fn current(
        &self,
        config: &crate::SharedConfig,
        db: &nuo_persistence::db::PersistenceHandle,
        target: &nuo_persistence::config::Schedule,
        oldest_anchor: Option<Timestamp>,
    ) -> bool {
        if self.origin.is_some() {
            let Ok(items) = super::sharing::read_shared(config, db, target, Timestamp::now()).await
            else {
                return false;
            };
            if !items.iter().any(|item| item.seed == *self) {
                return false;
            }
        }
        let now = Timestamp::now();
        target.team.as_ref().is_some_and(|policy| {
            self.valid(policy, now)
                && oldest_anchor.is_none_or(|at| {
                    policy
                        .patrol
                        .is_some_and(|p| fresh(at, now, p.recheck_after_secs))
                })
        })
    }

    pub(super) fn valid(&self, policy: &Team, at: Timestamp) -> bool {
        let (Some(config), Some(patrol)) = (&policy.exploration, policy.patrol) else {
            return false;
        };
        Finding::valid_key(&self.key)
            && valid_digest(&self.topic)
            && valid_digest(&self.url)
            && valid_digest(&self.resource)
            && fresh(self.evidence_at, at, patrol.recheck_after_secs)
            && self.origin.as_ref().is_none_or(|o| {
                config.share_from.as_ref() == Some(&o.schedule)
                    && o.attempt > 0
                    && (1..=31_536_000).contains(&o.ttl)
                    && fresh(self.evidence_at, at, o.ttl)
            })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Shared {
    pub seed: Seed,
    finding: Finding,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum ResultKind {
    Verified,
    Duplicate,
    Empty,
    Failed,
    Unconfirmed,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Receipt {
    pub(super) seed: Seed,
    pub(super) domain: String,
    pub(super) started: Timestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) issue: Option<String>,
    pub(super) outcome: ResultKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) discovery: Option<Seed>,
}

fn review_id(key: &str, summary_hash: &str, url_hash: &str, at: Timestamp) -> String {
    digest(&json!([key, summary_hash, url_hash, at]).to_string())
}

pub(super) fn verification(f: &Finding, at: Timestamp) -> String {
    review_id(&f.key, &digest(&f.summary), &digest(&f.url), at)
}

impl Receipt {
    pub(super) fn topic(&self) -> &str {
        &self.seed.topic
    }

    pub(super) fn result_identity(&self) -> Option<(String, String)> {
        let d = self.discovery.as_ref()?;
        Some((
            d.key.clone(),
            review_id(&d.key, &d.topic, &d.url, d.evidence_at),
        ))
    }

    pub fn verified_key(&self) -> Option<&str> {
        self.discovery.as_ref().map(|d| d.key.as_str())
    }

    pub fn valid(
        &self,
        policy: &Team,
        domains: &[String],
        changed: &[String],
        attempts: u64,
        due: Timestamp,
        finished: Timestamp,
    ) -> bool {
        self.issue.is_some() == policy.agenda.is_some()
            && self.issue.as_ref().is_none_or(|id| valid_digest(id))
            && self.seed.valid(policy, self.started)
            && (due..=finished).contains(&self.started)
            && domains.contains(&self.domain)
            && policy
                .patrol
                .is_some_and(|p| p.runs_per_cycle as usize >= domains.len() + 3)
            && attempts > domains.len() as u64
            && (self.outcome == ResultKind::Verified) == self.discovery.is_some()
            && self.discovery.as_ref().is_none_or(|d| {
                d.origin.is_none()
                    && d.valid(policy, d.evidence_at)
                    && (self.started..=finished).contains(&d.evidence_at)
                    && d.key != self.seed.key
                    && d.topic != self.seed.topic
                    && d.url != self.seed.url
                    && d.resource != self.seed.resource
                    && changed.contains(&d.key)
                    && attempts >= domains.len() as u64 + 2
            })
    }
}

fn observation(turn: &Turn) -> Option<&Finding> {
    if let Reply::Check { findings } = turn.settled.as_ref()?.reply.as_ref()? {
        findings.first()
    } else {
        None
    }
}

pub(super) fn confirmed(turns: &[Turn]) -> Option<(&str, &Finding, Timestamp)> {
    let [.., probe, check] = turns else {
        return None;
    };
    let Work::Explore { domain, .. } = &probe.work else {
        return None;
    };
    let Work::VerifyDiscovery { key } = &check.work else {
        return None;
    };
    let offer = observation(probe)?;
    let result = observation(check)?;
    (offer.key == *key
        && result.key == *key
        && offer.summary == result.summary
        && offer.url == result.url)
        .then_some((domain.as_str(), result, check.settled.as_ref()?.finished))
}

struct Topic {
    seed: Seed,
    aliases: BTreeSet<String>,
    domain: String,
    high: bool,
    idle: usize,
    age: usize,
    weight: i32,
    dormant: bool,
}

impl Topic {
    fn rank(&self) -> (bool, Reverse<i32>, bool, bool, &str) {
        (
            self.dormant,
            Reverse(self.age.min(crate::schedules::ledger::HISTORY) as i32 + self.weight),
            self.seed.origin.is_none(),
            !self.high,
            &self.seed.key,
        )
    }
}

impl Archive {
    fn topic(&self, seed: Seed, domain: String, high: bool, limit: u32, weight: i32) -> Topic {
        // Most recently explored topics go last. Nonproductive attempts
        // age out with the same ten-cycle history as the planner's scores.
        let mut history = self
            .expeditions()
            .filter(|(_, r)| r.seed.topic == seed.topic)
            .peekable();
        let age = history.peek().map_or(usize::MAX, |(age, _)| *age);
        let idle = history
            .take_while(|(_, r)| r.outcome != ResultKind::Verified)
            .count();
        Topic {
            seed,
            domain,
            high,
            aliases: BTreeSet::new(),
            idle,
            age,
            weight,
            dormant: idle >= limit as usize,
        }
    }

    pub(super) fn exploration_view(&self, state: &State, now: Timestamp) -> Value {
        let latest = self.expeditions().next().map(|(_, r)| r);
        // During an open cycle show the same challenges as the allocator.
        // Once closed, the folded knowledge already includes this cycle.
        let board = if state.completion().is_some() {
            Board::default()
        } else {
            state.board(&state.turns)
        };
        // In agenda mode only the questions are schedulable. Do not
        // advertise independent research topics as active.
        let topics = if state.policy.agenda.is_none() {
            self.topics(state, &board, now, &[])
        } else {
            vec![]
        };
        let attempted = self.expeditions().count();
        let verified = self
            .expeditions()
            .filter(|(_, r)| r.outcome == ResultKind::Verified)
            .count();
        let topics: Vec<_> = topics
            .iter()
            .map(|t| {
                let mut entry = json!({
                    "key":t.seed.key, "aliases":t.aliases, "domain":t.domain, "idle":t.idle,
                    "status":if t.dormant {"dormant"} else {"active"}
                });
                if super::patrol::learning::enabled(&state.policy) {
                    entry["topic"] = json!(t.seed.topic);
                    entry["adjustment"] = json!(t.weight);
                }
                entry
            })
            .collect();
        json!({"latest":latest,"topics":topics,"window":{"attempted":attempted,"verified":verified}})
    }

    fn topics(&self, state: &State, board: &Board, now: Timestamp, shared: &[Seed]) -> Vec<Topic> {
        let (Some(config), Some(patrol)) = (&state.policy.exploration, state.policy.patrol) else {
            return vec![];
        };
        let mut groups = BTreeMap::<String, Topic>::new();
        let mut add = |f: &Finding, domains: &BTreeSet<String>, evidence_at: Timestamp| {
            if !fresh(evidence_at, now, patrol.recheck_after_secs) {
                return;
            }
            let Some(scout) = state.scouts().iter().find(|s| {
                domains.contains(&s.domain)
                    || self
                        .organization
                        .as_ref()
                        .is_some_and(|o| o.inherited(&s.domain, domains))
            }) else {
                return;
            };
            let seed = Seed::local(f, evidence_at);
            let weight = self.research_weight(f, now, patrol.recheck_after_secs);
            if let Some(t) = groups.get_mut(&seed.topic) {
                t.high |= f.high();
                if weight > t.weight {
                    t.aliases.insert(std::mem::replace(&mut t.seed, seed).key);
                    t.domain.clone_from(&scout.domain);
                    t.weight = weight;
                } else {
                    t.aliases.insert(seed.key);
                }
            } else {
                groups.insert(
                    seed.topic.clone(),
                    self.topic(
                        seed,
                        scout.domain.clone(),
                        f.high(),
                        config.idle_cycles,
                        weight,
                    ),
                );
            }
        };
        // A challenged or expired subject cannot be resurrected via history.
        for (key, entry) in &board.subjects {
            if let (Some(f), Some(at)) = (entry.accepted(), entry.evidence_time()) {
                // Repeating a survey cannot extend an existing deadline.
                let evidence_at = self
                    .knowledge
                    .get(key)
                    .filter(|_| entry.review.is_none())
                    .map_or(at, |old| old.verified_at.min(at));
                add(f, &entry.survey_supporters(f), evidence_at);
            }
        }
        for (key, f) in &self.knowledge {
            if !board.subjects.contains_key(key) && !f.needs_review && !self.challenged(key) {
                add(&f.current, &f.domains, f.verified_at);
            }
        }
        if let Some(scout) = state.scouts().first() {
            for seed in shared {
                if seed.origin.is_some()
                    && seed.valid(&state.policy, now)
                    && !self.knowledge.contains_key(&seed.key)
                    && !board.subjects.contains_key(&seed.key)
                    && !self.disputes.contains_key(&seed.key)
                    && !self
                        .knowledge
                        .values()
                        .any(|f| digest(&f.current.summary) == seed.topic)
                {
                    groups.entry(seed.topic.clone()).or_insert_with(|| {
                        self.topic(
                            seed.clone(),
                            scout.domain.clone(),
                            false,
                            config.idle_cycles,
                            self.direction_weight(&seed.topic, now, patrol.recheck_after_secs),
                        )
                    });
                }
            }
        }
        let mut topics: Vec<_> = groups.into_values().collect();
        topics.sort_by(|a, b| a.rank().cmp(&b.rank()));
        topics
    }
}

fn fresh(at: Timestamp, now: Timestamp, ttl: u32) -> bool {
    (0..i128::from(ttl) * 1_000_000_000).contains(&(now.as_nanosecond() - at.as_nanosecond()))
}

impl State {
    pub(super) fn can_explore(&self, turns: &[Turn]) -> bool {
        self.policy.exploration.is_some()
            && turns.len() >= self.scouts().len()
            && turns.len() + 3 <= self.cycle_limit()
            && turns.iter().all(|t| {
                !matches!(t.work, Work::Explore { .. } | Work::Synthesize)
                    && t.settled
                        .as_ref()
                        .is_some_and(|done| done.outcome == Outcome::Succeeded)
            })
    }

    pub(super) fn explore(
        &self,
        turns: &[Turn],
        board: &Board,
        now: Timestamp,
        shared: &[Seed],
    ) -> Option<Work> {
        if !self.can_explore(turns)
            || !board.dismissed_leads.is_empty()
            || board.subjects.values().any(|s| s.accepted().is_none())
        {
            return None;
        }
        if self.policy.agenda.is_some() {
            return self.archive.as_ref()?.agenda_work(self, board, now, shared);
        }
        let t = self
            .archive
            .as_ref()?
            .topics(self, board, now, shared)
            .into_iter()
            .find(|t| !t.dormant)?;
        Some(Work::Explore {
            domain: t.domain,
            seed: Box::new(t.seed),
            issue: None,
        })
    }

    pub(super) fn seed_finding<'a>(
        &'a self,
        board: &'a Board,
        seed: &Seed,
        shared: &'a [Shared],
    ) -> Option<&'a Finding> {
        if seed.origin.is_some() {
            return shared.iter().find(|x| x.seed == *seed).map(|x| &x.finding);
        }
        board
            .subjects
            .get(&seed.key)
            .and_then(|s| s.accepted())
            .or_else(|| {
                self.archive
                    .as_ref()?
                    .knowledge
                    .get(&seed.key)
                    .map(|f| &f.current)
            })
    }

    pub(super) fn discovery<'a>(&self, turns: &'a [Turn], board: &Board) -> Option<&'a Finding> {
        let last = turns.last()?;
        let Work::Explore { seed, .. } = &last.work else {
            return None;
        };
        let f = observation(last)?;
        let archive = self.archive.as_ref()?;
        // Model labels alone do not establish novelty. A new direction
        // needs an unseen key, a distinct statement and a new source URL.
        let page = resource(&f.url);
        let repeats = |old: &Finding| old.summary == f.summary || resource(&old.url) == page;
        if seed.key == f.key
            || seed.topic == digest(&f.summary)
            || seed.resource == page
            || board.subjects.contains_key(&f.key)
            || archive.knowledge.contains_key(&f.key)
            || board.observations().any(repeats)
            || archive
                .knowledge
                .values()
                .any(|old| repeats(&old.current) || old.previous.as_ref().is_some_and(repeats))
        {
            return None;
        }
        Some(f)
    }

    pub(super) fn expedition(&self, board: &Board) -> Option<Receipt> {
        let (i, probe) = self
            .turns
            .iter()
            .enumerate()
            .find(|(_, t)| matches!(t.work, Work::Explore { .. }))?;
        let Work::Explore {
            domain,
            seed,
            issue,
        } = &probe.work
        else {
            return None;
        };
        let verified = self
            .turns
            .get(..i + 2)
            .and_then(confirmed)
            .map(|(_, f, verified_at)| Seed::local(f, verified_at));
        let outcome = if verified.is_some() {
            ResultKind::Verified
        } else if probe.settled.as_ref()?.outcome != Outcome::Succeeded {
            ResultKind::Failed
        } else if observation(probe).is_none() {
            ResultKind::Empty
        } else if matches!(
            self.turns.get(i + 1).map(|t| &t.work),
            Some(Work::VerifyDiscovery { .. })
        ) || self.discovery(&self.turns[..=i], board).is_some()
        {
            ResultKind::Unconfirmed
        } else {
            ResultKind::Duplicate
        };
        Some(Receipt {
            domain: domain.clone(),
            seed: (**seed).clone(),
            started: probe.started,
            issue: issue.clone(),
            outcome,
            discovery: verified,
        })
    }
}

pub(super) fn exports(row: &Record, now: Timestamp) -> Vec<Shared> {
    let Some(state) = row.team.as_ref() else {
        return vec![];
    };
    if !state
        .policy
        .exploration
        .as_ref()
        .is_some_and(|e| e.publish_verified)
    {
        return vec![];
    }
    let Some(patrol) = state.policy.patrol else {
        return vec![];
    };
    let closed = state.closed();
    let Some(archive) = closed.as_ref().map(|(a, _)| a).or(state.archive.as_ref()) else {
        return vec![];
    };
    let pending = closed.is_none().then(|| state.board(&state.turns));
    archive
        .publishable()
        .filter_map(|(attempt, r)| {
            let mut seed = r.discovery.clone()?;
            let fact = archive.knowledge.get(&seed.key)?;
            if fact.needs_review
                || archive.challenged(&seed.key)
                || !fresh(fact.verified_at, now, patrol.recheck_after_secs)
                || Seed::local(&fact.current, fact.verified_at) != seed
                || pending
                    .as_ref()
                    .and_then(|b| b.subjects.get(&seed.key))
                    .is_some_and(|s| s.disputed())
            {
                return None;
            }
            seed.origin = Some(Origin {
                schedule: row.id.clone(),
                attempt,
                ttl: patrol.recheck_after_secs,
            });
            Some(Shared {
                seed,
                finding: fact.current.clone(),
            })
        })
        .collect()
}
