//! A ballot stores only the owner's decisions. Proposal text, eligibility
//! and the active roster belong to the schedule ledger.
use super::{
    FileLock, MAX_AGENDA_VOTES, MAX_RATINGS, Path, PathBuf, fsutil, lock, read, record_path,
};
use crate::schedules::tracking::Object;
use serde::{Deserialize, Deserializer, Serialize, de};
use std::{collections::BTreeMap, marker::PhantomData};

const MAX_VOTES: usize = 4;
const MAX_STRATEGY_VOTES: usize = 1;
const MAX_VERDICTS: usize = 16;

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case", try_from = "String")]
pub(in crate::schedules) enum Vote {
    Approve,
    Reject,
    Revoke,
}

pub(in crate::schedules) type Votes = BTreeMap<String, Vote>;

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase", try_from = "String")]
pub(in crate::schedules) enum Rating {
    Useful,
    Irrelevant,
    Disputed,
    Clear,
}

pub(in crate::schedules) type Ratings = BTreeMap<String, Rating>;

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase", try_from = "String")]
pub(in crate::schedules) enum AgendaAction {
    Approve,
    Reject,
    Stop,
    Clear,
}

pub(in crate::schedules) type AgendaVotes = BTreeMap<String, AgendaAction>;

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase", try_from = "String")]
pub(in crate::schedules) enum StrategyAction {
    Approve,
    Reject,
    Clear,
}

pub(in crate::schedules) type StrategyVotes = BTreeMap<String, StrategyAction>;

/// Only the owner can assess a strategic decision. Removing a verdict
/// deletes its entry, leaving the decision unassessed.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase", try_from = "String")]
pub(in crate::schedules) enum Verdict {
    Helpful,
    Mistake,
}

pub(in crate::schedules) type Verdicts = BTreeMap<String, Verdict>;

fn valid_ref(reference: &str) -> bool {
    reference.len() == 64
        && reference
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn decision<'a, T: TryFrom<String, Error = &'static str>>(
    kind: &str,
    reference: &'a str,
    label: &str,
) -> Result<(&'a str, T), String> {
    if !valid_ref(reference) {
        return Err(format!(
            "{kind} REF must be 64 lowercase hexadecimal characters"
        ));
    }
    Ok((reference, T::try_from(label.to_owned())?))
}

// Require a string decision even in local files. Serde's standard unit
// variant representation also accepts an object with a null payload.
impl TryFrom<String> for Vote {
    type Error = &'static str;

    fn try_from(op: String) -> Result<Self, Self::Error> {
        match op.as_str() {
            "approve" => Ok(Self::Approve),
            "reject" => Ok(Self::Reject),
            "revoke" => Ok(Self::Revoke),
            _ => Err("expected approve, reject or revoke"),
        }
    }
}

impl Vote {
    pub(in crate::schedules) fn request<'a>(
        op: &str,
        reference: &'a str,
    ) -> Result<(Self, &'a str), String> {
        let (reference, vote) = decision("proposal", reference, op)?;
        Ok((vote, reference))
    }
}

impl TryFrom<String> for Rating {
    type Error = &'static str;

    fn try_from(label: String) -> Result<Self, Self::Error> {
        match label.as_str() {
            "useful" => Ok(Self::Useful),
            "irrelevant" => Ok(Self::Irrelevant),
            "disputed" => Ok(Self::Disputed),
            "clear" => Ok(Self::Clear),
            _ => Err("expected useful, irrelevant, disputed or clear"),
        }
    }
}

impl Rating {
    pub(in crate::schedules) fn request<'a>(
        reference: &'a str,
        label: &str,
    ) -> Result<(&'a str, Self), String> {
        decision("feedback", reference, label)
    }
}

impl TryFrom<String> for AgendaAction {
    type Error = &'static str;

    fn try_from(label: String) -> Result<Self, Self::Error> {
        match label.as_str() {
            "approve" => Ok(Self::Approve),
            "reject" => Ok(Self::Reject),
            "stop" => Ok(Self::Stop),
            "clear" => Ok(Self::Clear),
            _ => Err("expected approve, reject, stop or clear"),
        }
    }
}

impl AgendaAction {
    pub(in crate::schedules) fn request<'a>(
        reference: &'a str,
        label: &str,
    ) -> Result<(&'a str, Self), String> {
        decision("agenda", reference, label)
    }
}

impl TryFrom<String> for StrategyAction {
    type Error = &'static str;

    fn try_from(label: String) -> Result<Self, Self::Error> {
        match label.as_str() {
            "approve" => Ok(Self::Approve),
            "reject" => Ok(Self::Reject),
            "clear" => Ok(Self::Clear),
            _ => Err("expected approve, reject or clear"),
        }
    }
}

impl StrategyAction {
    pub(in crate::schedules) fn request<'a>(
        reference: &'a str,
        label: &str,
    ) -> Result<(&'a str, Self), String> {
        decision("strategy", reference, label)
    }
}

impl TryFrom<String> for Verdict {
    type Error = &'static str;

    fn try_from(label: String) -> Result<Self, Self::Error> {
        match label.as_str() {
            "helpful" => Ok(Self::Helpful),
            "mistake" => Ok(Self::Mistake),
            _ => Err("expected helpful or mistake"),
        }
    }
}

#[derive(Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Snapshot {
    id: String,
    #[serde(deserialize_with = "read_decisions::<_, _, MAX_VOTES>")]
    votes: Votes,
    #[serde(
        default,
        skip_serializing_if = "Ratings::is_empty",
        deserialize_with = "read_decisions::<_, _, MAX_RATINGS>"
    )]
    ratings: Ratings,
    #[serde(
        default,
        skip_serializing_if = "AgendaVotes::is_empty",
        deserialize_with = "read_decisions::<_, _, MAX_AGENDA_VOTES>"
    )]
    agenda: AgendaVotes,
    #[serde(
        default,
        skip_serializing_if = "StrategyVotes::is_empty",
        deserialize_with = "read_decisions::<_, _, MAX_STRATEGY_VOTES>"
    )]
    strategy: StrategyVotes,
    #[serde(
        default,
        skip_serializing_if = "Verdicts::is_empty",
        deserialize_with = "read_decisions::<_, _, MAX_VERDICTS>"
    )]
    verdicts: Verdicts,
}

// A duplicate reference must never silently replace a conflicting decision.
pub(in crate::schedules) fn read_decisions<
    'de,
    D: Deserializer<'de>,
    T: Deserialize<'de>,
    const LIMIT: usize,
>(
    d: D,
) -> Result<BTreeMap<String, T>, D::Error> {
    struct Visitor<T, const N: usize>(PhantomData<T>);
    impl<'de, T: Deserialize<'de>, const N: usize> de::Visitor<'de> for Visitor<T, N> {
        type Value = BTreeMap<String, T>;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a bounded map of owner decisions")
        }

        fn visit_map<M: de::MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
            let mut entries = BTreeMap::new();
            while let Some((reference, decision)) = map.next_entry::<String, T>()? {
                if entries.len() >= N
                    || !valid_ref(&reference)
                    || entries.insert(reference, decision).is_some()
                {
                    return Err(de::Error::custom("invalid schedule ballot"));
                }
            }
            Ok(entries)
        }
    }
    d.deserialize_map(Visitor::<T, LIMIT>(PhantomData))
}

pub(in crate::schedules) struct Ballot {
    _lock: FileLock,
    path: PathBuf,
    snapshot: Snapshot,
}

impl Ballot {
    pub(super) fn open(root: &Path, id: &str) -> Result<Self, String> {
        let path = record_path(root, "ballot", id)?;
        let guard = lock(&path)?;
        let snapshot = match read::<Object<Snapshot>>(&path)? {
            Some(Object(snapshot)) if snapshot.id == id => snapshot,
            Some(_) => return Err("schedule ballot identity mismatch".into()),
            None => Snapshot {
                id: id.to_owned(),
                ..Snapshot::default()
            },
        };
        Ok(Self {
            _lock: guard,
            path,
            snapshot,
        })
    }

    pub(in crate::schedules) fn votes(&self) -> &Votes {
        &self.snapshot.votes
    }

    pub(in crate::schedules) fn ratings(&self) -> &Ratings {
        &self.snapshot.ratings
    }

    pub(in crate::schedules) fn agenda(&self) -> &AgendaVotes {
        &self.snapshot.agenda
    }

    pub(in crate::schedules) fn strategy(&self) -> &StrategyVotes {
        &self.snapshot.strategy
    }

    pub(in crate::schedules) fn verdicts(&self) -> &Verdicts {
        &self.snapshot.verdicts
    }

    pub(in crate::schedules) fn save(&mut self, votes: Votes) -> Result<(), String> {
        self.replace(Snapshot {
            votes,
            ..self.snapshot.clone()
        })
    }

    pub(in crate::schedules) fn save_ratings(&mut self, ratings: Ratings) -> Result<(), String> {
        self.replace(Snapshot {
            ratings,
            ..self.snapshot.clone()
        })
    }

    pub(in crate::schedules) fn save_agenda(&mut self, agenda: AgendaVotes) -> Result<(), String> {
        self.replace(Snapshot {
            agenda,
            ..self.snapshot.clone()
        })
    }

    pub(in crate::schedules) fn save_strategy(
        &mut self,
        strategy: StrategyVotes,
    ) -> Result<(), String> {
        self.replace(Snapshot {
            strategy,
            ..self.snapshot.clone()
        })
    }

    pub(in crate::schedules) fn save_verdicts(&mut self, verdicts: Verdicts) -> Result<(), String> {
        self.replace(Snapshot {
            verdicts,
            ..self.snapshot.clone()
        })
    }

    fn replace(&mut self, next: Snapshot) -> Result<(), String> {
        if next.votes.len() > MAX_VOTES
            || next.ratings.len() > MAX_RATINGS
            || next.agenda.len() > MAX_AGENDA_VOTES
            || next.strategy.len() > MAX_STRATEGY_VOTES
            || next.verdicts.len() > MAX_VERDICTS
            || !next
                .votes
                .keys()
                .chain(next.ratings.keys())
                .chain(next.agenda.keys())
                .chain(next.strategy.keys())
                .chain(next.verdicts.keys())
                .all(|r| valid_ref(r))
        {
            return Err("invalid schedule ballot".into());
        }
        if self.snapshot != next {
            fsutil::atomic_write_json(&self.path, &next)?;
            self.snapshot = next;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, sync::Barrier, thread};

    fn reference(n: u8) -> String {
        format!("{n:064x}")
    }

    #[test]
    fn requests_and_stored_decisions_use_canonical_labels_and_full_references() {
        let id = "0123456789abcdef".repeat(4);
        for (op, vote) in [
            ("approve", Vote::Approve),
            ("reject", Vote::Reject),
            ("revoke", Vote::Revoke),
        ] {
            assert_eq!(Vote::request(op, &id).unwrap(), (vote, id.as_str()));
            assert_eq!(serde_json::to_value(vote).unwrap(), op);
        }
        for (label, rating) in [
            ("useful", Rating::Useful),
            ("irrelevant", Rating::Irrelevant),
            ("disputed", Rating::Disputed),
            ("clear", Rating::Clear),
        ] {
            assert_eq!(Rating::request(&id, label).unwrap(), (id.as_str(), rating));
            assert_eq!(serde_json::to_value(rating).unwrap(), label);
            assert_eq!(
                serde_json::from_value::<Rating>(label.into()).unwrap(),
                rating
            );
        }
        for (label, action) in [
            ("approve", AgendaAction::Approve),
            ("reject", AgendaAction::Reject),
            ("stop", AgendaAction::Stop),
            ("clear", AgendaAction::Clear),
        ] {
            assert_eq!(
                AgendaAction::request(&id, label).unwrap(),
                (id.as_str(), action)
            );
            assert_eq!(serde_json::to_value(action).unwrap(), label);
            assert_eq!(
                serde_json::from_value::<AgendaAction>(label.into()).unwrap(),
                action
            );
        }
        for (label, action) in [
            ("approve", StrategyAction::Approve),
            ("reject", StrategyAction::Reject),
            ("clear", StrategyAction::Clear),
        ] {
            assert_eq!(
                StrategyAction::request(&id, label).unwrap(),
                (id.as_str(), action)
            );
            assert_eq!(serde_json::to_value(action).unwrap(), label);
            assert_eq!(
                serde_json::from_value::<StrategyAction>(label.into()).unwrap(),
                action
            );
        }
        assert!(Vote::request("Approve", &id).is_err());
        for label in ["Useful", "disputed ", "approve", ""] {
            assert!(Rating::request(&id, label).is_err());
        }
        for label in ["Approve", "stop ", "revoke", "useful", ""] {
            assert!(AgendaAction::request(&id, label).is_err());
            assert!(StrategyAction::request(&id, label).is_err());
        }
        assert!(StrategyAction::request(&id, "stop").is_err());
        for bad in [
            "a".repeat(63),
            "a".repeat(65),
            "A".repeat(64),
            "g".repeat(64),
            "é".repeat(32),
        ] {
            assert!(Vote::request("approve", &bad).is_err());
            assert!(Rating::request(&bad, "useful").is_err());
            assert!(AgendaAction::request(&bad, "stop").is_err());
            assert!(StrategyAction::request(&bad, "approve").is_err());
        }
    }

    #[test]
    fn concurrent_owners_share_an_exclusive_read_modify_replace_window() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let start = Barrier::new(MAX_VOTES * 3 + 2);
        let strategy = StrategyVotes::from([(reference(0), StrategyAction::Approve)]);
        let verdicts = Verdicts::from([(reference(0), Verdict::Mistake)]);
        thread::scope(|scope| {
            scope.spawn(|| {
                start.wait();
                Ballot::open(root, "news")
                    .unwrap()
                    .save_verdicts(verdicts.clone())
                    .unwrap();
            });
            scope.spawn(|| {
                start.wait();
                Ballot::open(root, "news")
                    .unwrap()
                    .save_strategy(strategy.clone())
                    .unwrap();
            });
            for i in 0..MAX_VOTES {
                let barrier = &start;
                scope.spawn(move || {
                    barrier.wait();
                    let mut ballot = Ballot::open(root, "news").unwrap();
                    let mut votes = ballot.votes().clone();
                    votes.insert(reference(i as u8), Vote::Approve);
                    ballot.save(votes).unwrap();
                });
                scope.spawn(move || {
                    barrier.wait();
                    let mut ballot = Ballot::open(root, "news").unwrap();
                    let mut ratings = ballot.ratings().clone();
                    ratings.insert(reference(i as u8), Rating::Useful);
                    ballot.save_ratings(ratings).unwrap();
                });
                scope.spawn(move || {
                    barrier.wait();
                    let mut ballot = Ballot::open(root, "news").unwrap();
                    let mut agenda = ballot.agenda().clone();
                    agenda.insert(reference(i as u8), AgendaAction::Reject);
                    ballot.save_agenda(agenda).unwrap();
                });
            }
        });
        let mut ballot = Ballot::open(root, "news").unwrap();
        let expected: Votes = (0..MAX_VOTES)
            .map(|i| (reference(i as u8), Vote::Approve))
            .collect();
        assert_eq!(ballot.votes(), &expected);
        let ratings: Ratings = expected
            .keys()
            .cloned()
            .map(|k| (k, Rating::Useful))
            .collect();
        assert_eq!(ballot.ratings(), &ratings);
        let agenda: AgendaVotes = expected
            .keys()
            .cloned()
            .map(|k| (k, AgendaAction::Reject))
            .collect();
        assert_eq!(ballot.agenda(), &agenda);
        assert_eq!(ballot.strategy(), &strategy);
        assert_eq!(ballot.verdicts(), &verdicts);
        let mut oversized = expected.clone();
        oversized.insert(reference(9), Vote::Reject);
        assert!(ballot.save(oversized).is_err());
        assert!(
            ballot
                .save(Votes::from([("invalid".into(), Vote::Approve)]))
                .is_err()
        );
        assert_eq!(ballot.votes(), &expected);
        drop(ballot);
        assert_eq!(Ballot::open(root, "news").unwrap().votes(), &expected);
        assert!(Ballot::open(root, "News").unwrap().votes().is_empty());
    }

    #[test]
    fn verdicts_are_isolated_bounded_and_removable_from_legacy_ballots() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let file = record_path(root, "ballot", "news").unwrap();
        let id = reference(0);
        let legacy = serde_json::json!({
            "id":"news",
            "votes":{(id.as_str()):"approve"},
            "ratings":{(id.as_str()):"useful"},
            "agenda":{(id.as_str()):"stop"},
            "strategy":{(id.as_str()):"reject"}
        });
        fsutil::atomic_write_json(&file, &legacy).unwrap();
        let mut ballot = Ballot::open(root, "news").unwrap();
        assert!(ballot.verdicts().is_empty());
        let mut expected: Verdicts = (0..16).map(|i| (reference(i), Verdict::Helpful)).collect();
        expected.insert(id.clone(), Verdict::Mistake);
        ballot.save_verdicts(expected.clone()).unwrap();
        let committed = fs::read(&file).unwrap();
        let stored: serde_json::Value = serde_json::from_slice(&committed).unwrap();
        assert_eq!(stored["verdicts"][id.as_str()], "mistake");
        assert_eq!(stored["verdicts"][reference(1).as_str()], "helpful");
        let mut oversized = expected.clone();
        oversized.insert(reference(16), Verdict::Mistake);
        assert!(ballot.save_verdicts(oversized).is_err());
        assert!(
            ballot
                .save_verdicts(Verdicts::from([("A".repeat(64), Verdict::Helpful)]))
                .is_err()
        );
        assert_eq!(ballot.verdicts(), &expected);
        assert_eq!(fs::read(&file).unwrap(), committed);
        drop(ballot);

        let mut other = Ballot::open(root, "News").unwrap();
        assert!(other.verdicts().is_empty());
        other
            .save_verdicts(Verdicts::from([(id.clone(), Verdict::Helpful)]))
            .unwrap();
        drop(other);
        let mut ballot = Ballot::open(root, "news").unwrap();
        assert_eq!(ballot.verdicts(), &expected);
        expected.remove(&id);
        ballot.save_verdicts(expected.clone()).unwrap();
        drop(ballot);
        let mut ballot = Ballot::open(root, "news").unwrap();
        assert_eq!(ballot.verdicts(), &expected);
        ballot.save_verdicts(Verdicts::new()).unwrap();
        let cleared: serde_json::Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        assert_eq!(cleared, legacy);
    }

    #[test]
    fn one_strategy_decision_round_trips_without_replacing_other_ballots() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let file = record_path(root, "ballot", "news").unwrap();
        let id = reference(1);
        let legacy = serde_json::json!({
            "id":"news",
            "votes":{(id.as_str()):"approve"},
            "ratings":{(id.as_str()):"useful"},
            "agenda":{(id.as_str()):"stop"}
        });
        fsutil::atomic_write_json(&file, &legacy).unwrap();
        let mut ballot = Ballot::open(root, "news").unwrap();
        assert!(ballot.strategy().is_empty());
        let strategy = StrategyVotes::from([(id, StrategyAction::Reject)]);
        ballot.save_strategy(strategy.clone()).unwrap();
        let committed = fs::read(&file).unwrap();
        let mut oversized = strategy.clone();
        oversized.insert(reference(2), StrategyAction::Approve);
        assert!(ballot.save_strategy(oversized).is_err());
        assert!(
            ballot
                .save_strategy(StrategyVotes::from([(
                    "bad".into(),
                    StrategyAction::Reject
                )]))
                .is_err()
        );
        assert_eq!(ballot.strategy(), &strategy);
        assert_eq!(fs::read(&file).unwrap(), committed);
        drop(ballot);
        let mut ballot = Ballot::open(root, "news").unwrap();
        assert_eq!(ballot.strategy(), &strategy);
        ballot.save_strategy(StrategyVotes::new()).unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&fs::read(&file).unwrap()).unwrap(),
            legacy
        );
    }

    #[test]
    fn agenda_capacity_and_clear_are_independent_of_votes_and_feedback() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let file = record_path(root, "ballot", "news").unwrap();
        // Even a full pre-agenda ballot must leave room for all eight actions.
        let votes: Votes = (0..MAX_VOTES)
            .map(|i| (reference(i as u8), Vote::Revoke))
            .collect();
        let ratings: Ratings = (0..MAX_RATINGS)
            .map(|i| (reference(i as u8), Rating::Irrelevant))
            .collect();
        let legacy = serde_json::json!({"id":"news","votes":votes,"ratings":ratings});
        fsutil::atomic_write_json(&file, &legacy).unwrap();
        let mut ballot = Ballot::open(root, "news").unwrap();
        assert!(ballot.agenda().is_empty());
        let agenda: AgendaVotes = (0..8).map(|i| (reference(i), AgendaAction::Stop)).collect();
        ballot.save_agenda(agenda.clone()).unwrap();
        let committed = fs::read(&file).unwrap();
        let mut oversized = agenda.clone();
        oversized.insert(reference(8), AgendaAction::Approve);
        assert!(ballot.save_agenda(oversized).is_err());
        assert!(
            ballot
                .save_agenda(AgendaVotes::from([("bad".into(), AgendaAction::Reject)]))
                .is_err()
        );
        assert_eq!(ballot.agenda(), &agenda);
        assert_eq!(fs::read(&file).unwrap(), committed);
        drop(ballot);
        let mut ballot = Ballot::open(root, "news").unwrap();
        assert_eq!(ballot.votes(), &votes);
        assert_eq!(ballot.ratings(), &ratings);
        assert_eq!(ballot.agenda(), &agenda);
        ballot.save_agenda(AgendaVotes::new()).unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&fs::read(&file).unwrap()).unwrap(),
            legacy
        );
    }

    #[test]
    fn legacy_ballots_keep_votes_through_capacity_failures_and_feedback_removal() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let file = record_path(root, "ballot", "news").unwrap();
        let mut votes = Votes::from([(reference(1), Vote::Reject)]);
        let legacy = serde_json::json!({"id":"news","votes":votes}).to_string();
        fsutil::atomic_write_bytes(&file, legacy.as_bytes()).unwrap();
        let mut ballot = Ballot::open(root, "news").unwrap();
        assert!(ballot.ratings().is_empty());
        assert_eq!(fs::read_to_string(&file).unwrap(), legacy);
        let ratings: Ratings = (0..MAX_RATINGS)
            .map(|i| (reference(i as u8), Rating::Disputed))
            .collect();
        ballot.save_ratings(ratings.clone()).unwrap();
        assert_eq!(ballot.votes(), &votes);
        votes.insert(reference(2), Vote::Approve);
        ballot.save(votes.clone()).unwrap();
        let committed = fs::read(&file).unwrap();
        let mut oversized = ratings.clone();
        oversized.insert(reference(MAX_RATINGS as u8), Rating::Useful);
        assert!(ballot.save_ratings(oversized).is_err());
        assert!(
            ballot
                .save_ratings(Ratings::from([("bad".into(), Rating::Useful)]))
                .is_err()
        );
        assert_eq!(ballot.ratings(), &ratings);
        assert_eq!(fs::read(&file).unwrap(), committed);
        drop(ballot);
        let mut ballot = Ballot::open(root, "news").unwrap();
        assert_eq!(ballot.ratings(), &ratings);
        assert_eq!(ballot.votes(), &votes);
        ballot.save_ratings(Ratings::new()).unwrap();
        drop(ballot);
        let ballot = Ballot::open(root, "news").unwrap();
        assert!(ballot.ratings().is_empty());
        assert_eq!(ballot.votes(), &votes);
    }

    #[test]
    fn the_next_claim_observes_committed_votes_and_ratings_including_removals() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let mut ballot = Ballot::open(root, "news").unwrap();
        assert!(!ballot.path.exists());
        let mut votes = Votes::from([(reference(1), Vote::Approve), (reference(2), Vote::Reject)]);
        ballot.save(votes.clone()).unwrap();
        let mut ratings = Ratings::from([(reference(1), Rating::Disputed)]);
        ballot.save_ratings(ratings.clone()).unwrap();
        thread::scope(|scope| {
            let (ready, wait) = std::sync::mpsc::channel();
            let claim = scope.spawn(move || {
                ready.send(()).unwrap();
                let guard = Ballot::open(root, "news").unwrap();
                (guard.votes().clone(), guard.ratings().clone())
            });
            wait.recv().unwrap();
            votes.remove(&reference(2));
            votes.insert(reference(1), Vote::Revoke);
            ballot.save(votes.clone()).unwrap();
            ratings.remove(&reference(1));
            ratings.insert(reference(2), Rating::Useful);
            ballot.save_ratings(ratings.clone()).unwrap();
            drop(ballot);
            assert_eq!(claim.join().unwrap(), (votes, ratings));
        });
    }

    #[test]
    fn malformed_ballots_are_never_treated_as_empty_or_repaired_implicitly() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        assert!(Ballot::open(root, "../outside").is_err());
        let file = record_path(root, "ballot", "news").unwrap();
        let id = reference(1);
        let many: Votes = (0..=MAX_VOTES)
            .map(|i| (reference(i as u8), Vote::Approve))
            .collect();
        let oversized: Ratings = (0..=MAX_RATINGS)
            .map(|i| (reference(i as u8), Rating::Irrelevant))
            .collect();
        let ratings = |value: &str| format!(r#"{{"id":"news","votes":{{}},"ratings":{value}}}"#);
        let agenda = |value: &str| format!(r#"{{"id":"news","votes":{{}},"agenda":{value}}}"#);
        let strategy = |value: &str| format!(r#"{{"id":"news","votes":{{}},"strategy":{value}}}"#);
        let verdicts = |value: &str| format!(r#"{{"id":"news","votes":{{}},"verdicts":{value}}}"#);
        let many_verdicts: Verdicts = (0..17).map(|i| (reference(i), Verdict::Helpful)).collect();
        let too_many: AgendaVotes = (0..=MAX_AGENDA_VOTES)
            .map(|i| (reference(i as u8), AgendaAction::Approve))
            .collect();
        for bytes in [
            "{".to_owned(),
            r#"["news",{}]"#.into(),
            r#"{"id":"other","votes":{}}"#.into(),
            r#"{"id":"news","votes":{},"votes":{}}"#.into(),
            r#"{"id":"news","votes":{},"role":"other"}"#.into(),
            r#"{"id":"news","votes":{"bad":"approve"}}"#.into(),
            format!(r#"{{"id":"news","votes":{{"{id}":"allow"}}}}"#),
            format!(r#"{{"id":"news","votes":{{"{id}":{{"approve":null}}}}}}"#),
            format!(r#"{{"id":"news","votes":{{"{id}":"approve","{id}":"reject"}}}}"#),
            serde_json::json!({"id":"news","votes":many}).to_string(),
            r#"{"id":"news","votes":{},"ratings":{},"ratings":{}}"#.into(),
            ratings("null"),
            ratings("[]"),
            ratings(r#"{"bad":"useful"}"#),
            ratings(&format!(r#"{{"{id}":"approve"}}"#)),
            ratings(&format!(r#"{{"{id}":false}}"#)),
            ratings(&format!(r#"{{"{id}":{{"clear":null}}}}"#)),
            ratings(&format!(r#"{{"{id}":"useful","{id}":"clear"}}"#)),
            ratings(&serde_json::to_string(&oversized).unwrap()),
            r#"{"id":"news","votes":{},"agenda":{},"agenda":{}}"#.into(),
            agenda("null"),
            agenda("[]"),
            agenda(r#"{"bad":"approve"}"#),
            agenda(&format!(r#"{{"{id}":"revoke"}}"#)),
            agenda(&format!(r#"{{"{id}":0}}"#)),
            agenda(&format!(r#"{{"{id}":{{"stop":null}}}}"#)),
            agenda(&format!(r#"{{"{id}":"approve","{id}":"stop"}}"#)),
            agenda(&serde_json::to_string(&too_many).unwrap()),
            r#"{"id":"news","votes":{},"strategy":{},"strategy":{}}"#.into(),
            strategy("null"),
            strategy("[]"),
            strategy(r#"{"bad":"approve"}"#),
            strategy(&format!(r#"{{"{id}":"stop"}}"#)),
            strategy(&format!(r#"{{"{id}":true}}"#)),
            strategy(&format!(r#"{{"{id}":{{"approve":null}}}}"#)),
            strategy(&format!(r#"{{"{id}":"approve","{id}":"reject"}}"#)),
            strategy(&format!(
                r#"{{"{id}":"approve","{}":"reject"}}"#,
                reference(2)
            )),
            r#"{"id":"news","votes":{},"verdicts":{},"verdicts":{}}"#.into(),
            verdicts("null"),
            verdicts("[]"),
            verdicts(r#"{"bad":"helpful"}"#),
            verdicts(&format!(r#"{{"{}":"mistake"}}"#, "A".repeat(64))),
            verdicts(&format!(r#"{{"{id}":"unrate"}}"#)),
            verdicts(&format!(r#"{{"{id}":"Helpful"}}"#)),
            verdicts(&format!(r#"{{"{id}":false}}"#)),
            verdicts(&format!(r#"{{"{id}":{{"mistake":null}}}}"#)),
            verdicts(&format!(r#"{{"{id}":"helpful","{id}":"mistake"}}"#)),
            verdicts(&serde_json::to_string(&many_verdicts).unwrap()),
            format!(
                r#"{{"id":"news","votes":{{}}}}{}"#,
                " ".repeat(super::super::MAX_BYTES)
            ),
        ] {
            fsutil::atomic_write_bytes(&file, bytes.as_bytes()).unwrap();
            assert!(Ballot::open(root, "news").is_err());
            assert_eq!(fs::read(&file).unwrap(), bytes.as_bytes());
        }
    }

    #[cfg(unix)]
    #[test]
    fn ballots_are_private_and_refuse_writable_or_linked_records() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let file = record_path(root, "ballot", "news").unwrap();
        let mut ballot = Ballot::open(root, "news").unwrap();
        ballot
            .save(Votes::from([(reference(1), Vote::Approve)]))
            .unwrap();
        drop(ballot);
        let permissions = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(permissions(&file), 0o600);
        assert_eq!(permissions(file.parent().unwrap()), 0o700);
        fs::set_permissions(&file, fs::Permissions::from_mode(0o620)).unwrap();
        assert!(Ballot::open(root, "news").is_err());
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
        let other = root.join("other");
        fs::hard_link(&file, &other).unwrap();
        assert!(Ballot::open(root, "news").is_err());
        fs::remove_file(&file).unwrap();
        symlink(&other, &file).unwrap();
        assert!(Ballot::open(root, "news").is_err());
    }
}
