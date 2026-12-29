//! Owner feedback applies at rollover, under the roster ballot lock.
//! Scores adjust optional work only. A challenge always requires a reviewer.
use super::{Archive, Board, Cycle, Finding, Record, State};
use crate::schedules::{
    signals::{MAX_RATINGS, Rating, Ratings},
    team::{
        board::reliability::{Reliability, host_id},
        exploration::{Receipt, digest, valid_digest, verification},
    },
};
use jiff::Timestamp;
use nuo_persistence::config::Team;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, VecDeque};

const WINDOW: u64 = 32;

fn version(f: &Finding) -> String {
    digest(&json!([f.key, f.summary, f.url]).to_string())
}

pub(in crate::schedules::team) fn enabled(policy: &Team) -> bool {
    policy
        .patrol
        .and_then(|p| p.planning)
        .is_some_and(|p| p.learning)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::schedules::team) struct Mark {
    version: String,
    pub(in crate::schedules::team) rating: Rating,
}

pub(in crate::schedules::team) type Feedback = BTreeMap<String, Mark>;

impl Cycle {
    pub(super) fn valid_feedback(&self, archive: &Archive, latest: bool) -> bool {
        self.feedback.len() <= MAX_RATINGS
            && (archive.learning.is_some() || self.feedback.is_empty())
            && self.feedback.iter().all(|(key, mark)| {
                Finding::valid_key(key)
                    && valid_digest(&mark.version)
                    && mark.rating != Rating::Clear
                    && (!latest
                        || archive
                            .knowledge
                            .get(key)
                            .is_some_and(|fact| version(&fact.current) == mark.version))
            })
    }
}

impl Archive {
    pub(in crate::schedules::team) fn rating(&self, key: &str) -> Option<Rating> {
        Some(self.cycles.front()?.feedback.get(key)?.rating)
    }

    pub(in crate::schedules::team) fn challenged(&self, key: &str) -> bool {
        self.rating(key) == Some(Rating::Disputed)
    }

    // A replacement, eviction or conclusive recheck ends a challenge. An
    // inconclusive review cannot turn a disputed observation back into fact.
    pub(super) fn continued_feedback(&self, board: &Board) -> Feedback {
        let Some(last) = self.cycles.front() else {
            return Feedback::new();
        };
        let mut feedback = last.feedback.clone();
        feedback.retain(|key, mark| {
            self.knowledge
                .get(key)
                .is_some_and(|f| version(&f.current) == mark.version)
                && !(mark.rating == Rating::Disputed
                    && board
                        .subjects
                        .get(key)
                        .is_some_and(|s| s.review.is_some() && s.accepted().is_some()))
        });
        feedback
    }

    // Bind references to the exact plan, settlement and evidence. Feedback
    // from another window is inert, even if a model reuses the same key.
    fn references(&self, row: &Record, state: &State) -> BTreeMap<String, String> {
        let Some(cycle) = self.cycles.front() else {
            return BTreeMap::new();
        };
        let scope = digest(
            &json!([
                "feedback-v1",
                row.id,
                row.session,
                row.role,
                row.at,
                row.every_secs,
                state.policy,
                state.objective_sha256,
                state.max_runs,
                cycle.last_attempt,
                cycle.finished
            ])
            .to_string(),
        );
        self.knowledge
            .iter()
            .map(|(k, fact)| {
                let reference =
                    digest(&json!([scope, version(&fact.current), fact.verified_at]).to_string());
                (reference, k.clone())
            })
            .collect()
    }

    pub(in crate::schedules::team) fn apply_ratings(
        &mut self,
        row: &Record,
        state: &State,
        ratings: &Ratings,
    ) {
        if self.learning.is_none() || ratings.is_empty() {
            return;
        }
        let references = self.references(row, state);
        let Some(cycle) = self.cycles.front_mut() else {
            return;
        };
        for (reference, &rating) in ratings {
            let Some(key) = references.get(reference) else {
                continue;
            };
            if rating == Rating::Clear {
                cycle.feedback.remove(key);
            } else {
                cycle.feedback.insert(
                    key.clone(),
                    Mark {
                        rating,
                        version: version(&self.knowledge[key].current),
                    },
                );
            }
        }
    }
}

impl Record {
    pub(in crate::schedules) fn learning_feedback(
        &self,
        ratings: &mut Ratings,
        request: Option<(&str, Rating)>,
    ) -> Result<Value, String> {
        let state = self
            .team
            .as_ref()
            .filter(|s| enabled(&s.policy))
            .ok_or("patrol learning is disabled")?;
        let closed = state.closed();
        let open = closed.is_some() && self.next_due.is_some();
        let archive = closed
            .as_ref()
            .map(|(a, _)| a)
            .or(state.archive.as_ref())
            .ok_or("missing patrol checkpoint")?;
        let references = archive.references(self, state);
        ratings.retain(|id, _| references.contains_key(id));
        if let Some((reference, rating)) = request {
            if !open {
                return Err("no open feedback window".into());
            }
            let key = references
                .get(reference)
                .ok_or("unknown or stale feedback reference")?;
            match (rating, archive.rating(key)) {
                (Rating::Clear, None) => {
                    ratings.remove(reference);
                }
                (r, Some(current)) if r == current => {
                    ratings.remove(reference);
                }
                _ => {
                    ratings.insert(reference.to_owned(), rating);
                }
            }
        }
        let mut findings = BTreeMap::new();
        for (reference, key) in references {
            let f = &archive.knowledge[&key].current;
            findings.insert(
                key.clone(),
                json!({
                    "key":key, "summary":f.summary, "url":f.url, "host":host_id(&f.url),
                    "rating":archive.rating(&key),
                    "pending":open.then(|| ratings.get(&reference)).flatten(),
                    "reference":open.then_some(&reference)
                }),
            );
        }
        Ok(json!({"id":self.id, "attempt":self.attempts, "open":open,
            "findings":findings.into_values().collect::<Vec<_>>() }))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Trial {
    cycle: u64,
    topic: String,
    result: Option<(String, String)>,
}

impl Trial {
    fn new(cycle: u64, receipt: &Receipt) -> Self {
        Self {
            cycle,
            topic: receipt.topic().to_owned(),
            result: receipt.result_identity(),
        }
    }
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Learning {
    pub sources: Reliability,
    trials: VecDeque<Trial>,
}

impl Learning {
    pub(super) fn observe(
        &mut self,
        board: &Board,
        before: &Archive,
        cycle: u64,
        receipt: Option<&Receipt>,
    ) {
        self.sources.observe(board, &before.knowledge, cycle);
        self.trials
            .retain(|t| cycle.saturating_sub(t.cycle) < WINDOW);
        if let Some(r) = receipt {
            self.trials.push_front(Trial::new(cycle, r));
        }
    }

    pub(super) fn valid(&self, archive: &Archive, policy: &Team) -> bool {
        let count = archive.count();
        self.sources.valid(count)
            && self.trials.len() <= WINDOW as usize
            && (policy.exploration.is_some() || self.trials.is_empty())
            && self
                .trials
                .iter()
                .zip(self.trials.iter().skip(1))
                .all(|(a, b)| a.cycle > b.cycle)
            && self.trials.iter().all(|t| {
                t.cycle > 0
                    && t.cycle <= count
                    && count - t.cycle < WINDOW
                    && valid_digest(&t.topic)
                    && t.result
                        .as_ref()
                        .is_none_or(|(k, v)| Finding::valid_key(k) && valid_digest(v))
            })
            && archive.cycles.iter().all(|c| {
                self.trials.iter().find(|t| t.cycle == c.number)
                    == c.exploration
                        .as_ref()
                        .map(|r| Trial::new(c.number, r))
                        .as_ref()
            })
    }
}

#[derive(Default, Serialize)]
struct Yield {
    attempted: i32,
    verified: i32,
    retained: i32,
    useful: i32,
    irrelevant: i32,
    score: i32,
}

impl Archive {
    // Recompute credit from the current version. A superseded or challenged
    // result keeps its historical count but loses its influence on ranking.
    fn yield_for(&self, topic: &str, now: Timestamp, ttl: u32) -> Yield {
        let mut y = Yield::default();
        let Some(learning) = &self.learning else {
            return y;
        };
        for trial in learning.trials.iter().filter(|t| t.topic == topic) {
            y.attempted += 1;
            let Some((key, id)) = &trial.result else {
                continue;
            };
            y.verified += 1;
            if self.challenged(key)
                || !self.knowledge.get(key).is_some_and(|fact| {
                    fact.verified_at <= now
                        && !fact.expired(now, ttl)
                        && verification(&fact.current, fact.verified_at) == *id
                })
            {
                continue;
            }
            y.retained += 1;
            match self.rating(key) {
                Some(Rating::Useful) => y.useful += 1,
                Some(Rating::Irrelevant) => y.irrelevant += 1,
                _ => {}
            }
        }
        y.score = (2 * y.retained - y.attempted + y.useful - y.irrelevant).clamp(-2, 2);
        y
    }

    pub(in crate::schedules::team) fn research_weight(
        &self,
        finding: &Finding,
        now: Timestamp,
        ttl: u32,
    ) -> i32 {
        let Some(learning) = &self.learning else {
            return 0;
        };
        match self
            .cycles
            .front()
            .and_then(|c| c.feedback.get(&finding.key))
            .filter(|mark| mark.version == version(finding))
            .map(|mark| mark.rating)
        {
            Some(Rating::Useful) => 3,
            Some(Rating::Irrelevant) => -3,
            _ => (learning.sources.score(&finding.url)
                + self.direction_weight(&digest(&finding.summary), now, ttl))
            .clamp(-2, 2),
        }
    }

    pub(in crate::schedules::team) fn direction_weight(
        &self,
        topic: &str,
        now: Timestamp,
        ttl: u32,
    ) -> i32 {
        self.yield_for(topic, now, ttl).score
    }

    pub(super) fn learning_view(&self, now: Timestamp, ttl: u32) -> Option<Value> {
        let learning = self.learning.as_ref()?;
        let ratings: Ratings = self
            .cycles
            .front()
            .into_iter()
            .flat_map(|c| &c.feedback)
            .map(|(key, m)| (key.clone(), m.rating))
            .collect();
        let directions: BTreeMap<_, _> = learning
            .trials
            .iter()
            .map(|t| (&t.topic, self.yield_for(&t.topic, now, ttl)))
            .collect();
        Some(
            json!({"window_cycles":WINDOW,"ratings":ratings,"sources":learning.sources.view(),"directions":directions}),
        )
    }
}
