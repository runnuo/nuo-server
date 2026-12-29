//! An owner-visible receipt for an unsuccessful synthesis. It describes the
//! board at settlement and never supplies a reply, a change or model context.
use super::{
    Archive, Board, Finding,
    contract::MAX_ITEMS,
    exploration::digest,
    knowledge::{MAX_DISPUTES, MAX_FACTS},
};
use crate::schedules::tracking::MAX_BATCH;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeSet;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Fallback {
    accepted_count: usize,
    withheld_count: usize,
    reviewed_keys: Vec<String>,
    findings: Vec<Finding>,
    sha256: String,
}

impl Fallback {
    pub(super) fn capture(
        board: &Board,
        patrol: Option<(&Archive, u32)>,
        attempt: u64,
        finished: Timestamp,
    ) -> Self {
        let mut accepted = Vec::new();
        let mut reviewed_keys = Vec::new();
        for (key, subject) in &board.subjects {
            let Some(item) = subject.accepted() else {
                continue;
            };
            // A long synthesis may outlive a fact's recheck deadline. Check
            // the committed version without importing any older claims.
            if let Some((archive, ttl)) = patrol
                && !archive.knowledge.get(key).is_some_and(|fact| {
                    fact.current.summary == item.summary
                        && fact.current.url == item.url
                        && fact.verified_at <= finished
                        && !fact.expired(finished, ttl)
                })
            {
                continue;
            }
            if subject.reviewed(item) {
                reviewed_keys.push(key.clone());
            }
            accepted.push(item);
        }
        let accepted_count = accepted.len();
        // Preserve independent checks under pressure from self-rated priority.
        let findings = Board::bounded_with_preference(accepted, &reviewed_keys);
        reviewed_keys.retain(|key| findings.iter().any(|f| &f.key == key));
        let mut receipt = Self {
            accepted_count,
            withheld_count: board.len() - accepted_count,
            reviewed_keys,
            findings,
            sha256: String::new(),
        };
        receipt.sha256 = receipt.fingerprint(attempt, finished);
        receipt
    }

    // Once the next cycle starts the original turns are gone. Bind this
    // bounded snapshot to the exact settlement independently of notify.
    fn fingerprint(&self, attempt: u64, finished: Timestamp) -> String {
        digest(
            &json!([
                attempt,
                finished,
                self.accepted_count,
                self.withheld_count,
                self.reviewed_keys,
                self.findings
            ])
            .to_string(),
        )
    }

    pub(super) fn valid(&self, attempt: u64, finished: Timestamp, domains: usize) -> bool {
        let mut keys = BTreeSet::new();
        let max_subjects = MAX_FACTS + MAX_DISPUTES + domains * MAX_ITEMS + 1;
        self.accepted_count <= MAX_FACTS
            && self.withheld_count <= max_subjects - self.accepted_count
            && self.findings.len() <= self.accepted_count.min(MAX_BATCH)
            && self.findings.is_empty() == (self.accepted_count == 0)
            && self.findings.iter().all(|item| {
                let mut normalized = item.clone();
                keys.insert(&item.key) && normalized.normalize().is_ok() && &normalized == item
            })
            && self.reviewed_keys.windows(2).all(|w| w[0] < w[1])
            && self.reviewed_keys.iter().all(|key| keys.contains(key))
            && Board::bounded_with_preference(self.findings.iter().collect(), &self.reviewed_keys)
                == self.findings
            && self.sha256 == self.fingerprint(attempt, finished)
    }

    pub(super) fn view(snapshot: Option<&Self>, attempt: u64, finished: Timestamp) -> Value {
        let Some(s) = snapshot else {
            // Earlier patrols retained only change keys and filtered alerts.
            // They cannot reproduce the evidence on the original board.
            return json!({"source":"unavailable","attempt":attempt,"as_of":finished});
        };
        json!({
            "source":"accepted_findings", "attempt":attempt, "as_of":finished,
            "accepted_count":s.accepted_count, "withheld_count":s.withheld_count,
            "truncated":s.accepted_count > s.findings.len(),
            "reviewed_keys":s.reviewed_keys, "findings":s.findings,
        })
    }
}
