//! Attribute a probe once, to the revision which introduced its target.
//! A later split, merger or retirement freezes that target's standing.
//! Keep input records bounded by the existing revision and probe limits.
use super::super::{Usage, agenda::Charge};
use super::{Archive, Change, Rating, Seed, State, Verdict};
use crate::schedules::team::exploration::ResultKind;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(in crate::schedules::team::patrol) enum Standing {
    NoAnswer,
    Unconfirmed,
    Verified,
    Useful,
    Disputed,
    Irrelevant,
    Replaced,
    Stale,
    NeedsReview,
    Evicted,
    // Older changes retained charges but no evidence snapshot at removal.
    Unknown,
}

impl Standing {
    pub(in crate::schedules::team::patrol) fn gap(self) -> Option<&'static str> {
        Some(match self {
            Self::Verified | Self::Useful => return None,
            Self::NoAnswer => "no_answer",
            Self::Unconfirmed => "unconfirmed",
            Self::Disputed => "disputed",
            Self::Irrelevant => "irrelevant",
            Self::Replaced => "replaced",
            Self::Stale => "stale",
            Self::NeedsReview => "needs_review",
            Self::Evicted => "evicted",
            Self::Unknown => "unknown",
        })
    }
}

impl Archive {
    // A rating of a replacement version must never be attributed to the
    // original discovery, even when the publisher reused its key.
    pub(in crate::schedules::team::patrol) fn standing(
        &self,
        state: &State,
        id: &str,
        at: Timestamp,
    ) -> Standing {
        let Some(seed) = self.answer(id) else {
            return if self.probes(id) == 0 {
                Standing::NoAnswer
            } else {
                Standing::Unconfirmed
            };
        };
        let key = &seed.key;
        let Some(fact) = self.knowledge.get(key) else {
            return Standing::Evicted;
        };
        if Seed::local(&fact.current, fact.verified_at) != *seed {
            return Standing::Replaced;
        }
        if self.disputes.contains_key(key) || self.challenged(key) {
            return Standing::Disputed;
        }
        if self.rating(key) == Some(Rating::Irrelevant) {
            return Standing::Irrelevant;
        }
        if fact.needs_review {
            return Standing::NeedsReview;
        }
        if !seed.valid(&state.policy, at) {
            return Standing::Stale;
        }
        if self.rating(key) == Some(Rating::Useful) {
            Standing::Useful
        } else {
            Standing::Verified
        }
    }

    pub(super) fn retirement(
        &self,
        state: &State,
        from: &[String],
        at: Timestamp,
    ) -> Option<Vec<Standing>> {
        (!from.is_empty()).then(|| from.iter().map(|id| self.standing(state, id, at)).collect())
    }

    pub(super) fn valid_retirement(&self, state: &State, change: &Change) -> bool {
        let Some(snapshot) = &change.retired else {
            return true;
        };
        let from = &change.proposal.from;
        !from.is_empty()
            && from.len() == snapshot.len()
            && from.iter().zip(snapshot).all(|(id, &standing)| {
                if change.cycle == self.count()
                    && self.standing(state, id, change.applied) != standing
                {
                    return false;
                }
                match standing {
                    Standing::Unknown => false,
                    Standing::NoAnswer => self.probes(id) == 0,
                    Standing::Unconfirmed => self.probes(id) > 0 && self.answer(id).is_none(),
                    _ => self.answer(id).is_some(),
                }
            })
    }
}

#[derive(Serialize)]
struct Target<'a> {
    id: &'a str,
    standing: Standing,
    retired_after: Option<u64>,
    probes: u32,
    verified: u32,
    first_verified_cycle: Option<u64>,
}

// Unknown usage is sticky. Keep the known subtotal and suppress the attempt
// total if even one historical probe lacks an investigation record.
#[derive(Default, Serialize)]
struct Metrics {
    targets: u32,
    satisfied: u32,
    useful: u32,
    unknown: u32,
    lost_credit: u32,
    untried: u32,
    unanswered: u32,
    pending: u32,
    probes: u32,
    verified: u32,
    empty: u32,
    duplicate: u32,
    failed: u32,
    unconfirmed: u32,
    missing_detail: u32,
    attempts: Option<u32>,
    usage: Usage,
    completion_rate: Option<f64>,
}

impl Metrics {
    fn record(&mut self, charge: &Charge) {
        self.probes += 1;
        self.verified += u32::from(charge.answer.is_some());
        let Some(detail) = &charge.detail else {
            self.missing_detail += 1;
            self.usage.incomplete = true;
            self.attempts = None;
            return;
        };
        self.attempts = self.attempts.map(|n| n + detail.attempts);
        self.usage = self.usage.plus(detail.usage);
        match detail.outcome {
            ResultKind::Verified => (),
            ResultKind::Empty => self.empty += 1,
            ResultKind::Duplicate => self.duplicate += 1,
            ResultKind::Failed => self.failed += 1,
            ResultKind::Unconfirmed => self.unconfirmed += 1,
        }
    }

    fn include(&mut self, target: &Target<'_>, pending: bool) {
        self.targets += 1;
        self.pending += u32::from(pending);
        match target.standing {
            Standing::NoAnswer => self.untried += 1,
            Standing::Unconfirmed => self.unanswered += 1,
            Standing::Unknown => self.unknown += 1,
            Standing::Useful | Standing::Verified => {
                self.satisfied += 1;
                self.useful += u32::from(target.standing == Standing::Useful);
            }
            _ => self.lost_credit += 1,
        }
    }
}

struct Report<'a> {
    targets: Vec<Target<'a>>,
    metrics: Metrics,
}

pub(super) struct Evaluation<'a> {
    pub archive: &'a Archive,
    pub state: &'a State,
    pub at: Timestamp,
    pub pending: Option<&'a str>,
}

impl Evaluation<'_> {
    fn verdict(&self, index: usize) -> Option<Verdict> {
        self.archive.verdicts().get(index).copied().flatten()
    }

    pub(super) fn verdict_totals(&self) -> Value {
        let mut helpful = 0usize;
        let mut mistake = 0usize;
        for verdict in self.archive.verdicts().iter().flatten() {
            match verdict {
                Verdict::Helpful => helpful += 1,
                Verdict::Mistake => mistake += 1,
            }
        }
        let rated = helpful + mistake;
        json!({
            "helpful": helpful,
            "mistake": mistake,
            "unrated": self.archive.revisions.len() - rated,
            "mistake_rate": (rated>0).then(|| mistake as f64 / rated as f64),
        })
    }

    fn outcome(&self, id: &str) -> (Standing, Option<u64>) {
        for c in &self.archive.revisions {
            if let Some(index) = c.proposal.from.iter().position(|m| m == id) {
                let standing = c
                    .retired
                    .as_ref()
                    .and_then(|s| s.get(index))
                    .copied()
                    .unwrap_or_else(|| {
                        // No probes and no verified answers are both knowable
                        // without inferring a historical evidence version.
                        if self.archive.answer(id).is_some() {
                            Standing::Unknown
                        } else {
                            self.archive.standing(self.state, id, self.at)
                        }
                    });
                return (standing, Some(c.cycle));
            }
        }
        (self.archive.standing(self.state, id, self.at), None)
    }

    fn report<'a>(&self, ids: impl Iterator<Item = &'a str>) -> Report<'a> {
        let mut metrics = Metrics {
            attempts: Some(0),
            ..Default::default()
        };
        let mut targets = Vec::new();
        for id in ids {
            let (standing, retired_after) = self.outcome(id);
            let mut target = Target {
                id,
                standing,
                retired_after,
                probes: 0,
                verified: 0,
                first_verified_cycle: None,
            };
            for charge in self
                .archive
                .investments
                .iter()
                .filter(|c| c.milestone == id)
            {
                metrics.record(charge);
                target.probes += 1;
                if charge.answer.is_some() {
                    target.first_verified_cycle.get_or_insert(charge.cycle);
                    target.verified += 1;
                }
            }
            metrics.include(&target, self.pending == Some(id));
            targets.push(target);
        }
        if metrics.targets != 0 && metrics.unknown == 0 {
            metrics.completion_rate =
                Some(f64::from(metrics.satisfied) / f64::from(metrics.targets));
        }
        Report { targets, metrics }
    }

    pub(super) fn summary<'a>(&self, ids: impl Iterator<Item = &'a str>) -> Value {
        json!(self.report(ids).metrics)
    }

    // Model-facing history must fit even at the maximum number of changes.
    // Omit raw findings, owner text and incomplete price estimates.
    pub(super) fn brief(&self, index: usize, change: &Change) -> Value {
        let report = self.report(change.proposal.to.iter().map(|m| m.id.as_str()));
        let m = report.metrics;
        json!({
            "verdict": self.verdict(index),
            "cycle": change.cycle,
            "action": change.proposal.action,
            "from": change.proposal.from,
            "to": change.proposal.to.iter().map(|m| &m.id).collect::<Vec<_>>(),
            "removed_standing": change.retired,
            "evaluation": {
                "probes": m.probes, "verified": m.verified, "satisfied": m.satisfied,
                "useful": m.useful, "lost_credit": m.lost_credit, "unknown": m.unknown,
                "cost_nano_usd": (!m.usage.incomplete).then_some(m.usage.cost_nano_usd),
            }
        })
    }

    pub(super) fn detail(&self, index: usize, change: &Change) -> Value {
        let added = self.report(change.proposal.to.iter().map(|m| m.id.as_str()));
        let removed = self.report(change.proposal.from.iter().map(String::as_str));
        json!({
            "verdict": self.verdict(index),
            "cycle": change.cycle, "attempt": change.attempt, "applied": change.applied,
            "proposal": change.proposal, "reference": change.reference, "domains": change.proof.domains,
            "targets": added.targets, "removed": removed.targets, "evaluation": added.metrics,
        })
    }
}
