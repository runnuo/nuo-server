//! Request attempts live independently of transcript lineage. The index is
//! transient. Snapshots retain the original JSON array in insertion order.

use super::ThreadData;
use nuo_protocol::{RequestUsageKey, RequestUsageRecord, RequestUsageSource};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(from = "Vec<RequestUsageRecord>")]
pub(crate) struct Ledger {
    records: Vec<RequestUsageRecord>,
    positions: HashMap<RequestUsageKey, usize>,
}

impl Serialize for Ledger {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.records.serialize(serializer)
    }
}

impl From<Vec<RequestUsageRecord>> for Ledger {
    fn from(records: Vec<RequestUsageRecord>) -> Self {
        let mut ledger = Self::default();
        for record in records {
            ledger.upsert(record);
        }
        ledger
    }
}

impl Ledger {
    pub(crate) fn records(&self) -> &[RequestUsageRecord] {
        &self.records
    }

    fn get(&self, key: &RequestUsageKey) -> Option<&RequestUsageRecord> {
        self.positions.get(key).map(|&index| &self.records[index])
    }

    /// Return only the previous value needed to roll back this key.
    fn upsert(&mut self, record: RequestUsageRecord) -> Option<(usize, RequestUsageRecord)> {
        if let Some(&index) = self.positions.get(&record.key) {
            return Some((index, std::mem::replace(&mut self.records[index], record)));
        }
        self.positions
            .insert(record.key.clone(), self.records.len());
        self.records.push(record);
        None
    }

    pub(super) fn restore(&mut self, undo: Undo) {
        for change in undo.into_iter().rev() {
            if let Some((index, old)) = change {
                self.records[index] = old;
            } else if let Some(last) = self.records.pop() {
                self.positions.remove(&last.key);
            }
        }
    }
}

// One entry for each changed attempt. None denotes an appended key.
pub(super) type Undo = Vec<Option<(usize, RequestUsageRecord)>>;

/// A delayed in-flight checkpoint cannot reopen a settled attempt. Authoritative
/// counts may gain metadata but cannot be silently overwritten.
pub(crate) fn should_update(
    old: &RequestUsageRecord,
    new: &RequestUsageRecord,
) -> Result<bool, String> {
    if old == new {
        return Ok(false);
    }
    if old.status.is_terminal() {
        if !new.status.is_terminal() {
            return Ok(false);
        }
        if old.source == RequestUsageSource::Reported {
            if new.source != RequestUsageSource::Reported {
                return Ok(false);
            }
            if old.prompt_tokens != new.prompt_tokens
                || old.completion_tokens != new.completion_tokens
                || old.total_tokens != new.total_tokens
            {
                return Err(format!("conflicting reported usage for {:?}", new.key));
            }
        }
    }
    Ok(true)
}

impl ThreadData {
    /// Validate the whole batch before mutating the session. Coalesce repeated
    /// keys so a checkpoint records at most one change per attempt.
    pub(super) fn stage_usage(
        &mut self,
        incoming: &[RequestUsageRecord],
        undo: &mut Undo,
    ) -> Result<Vec<RequestUsageRecord>, String> {
        let ledger = &mut self.request_usage_records;
        let mut changes = Ledger::default();
        for record in incoming {
            if record.key.session_id != self.id {
                return Err("request usage record belongs to another session".to_string());
            }
            if let Some(old) = changes.get(&record.key).or_else(|| ledger.get(&record.key))
                && !should_update(old, record)?
            {
                continue;
            }
            changes.upsert(record.clone());
        }
        for record in &changes.records {
            undo.push(ledger.upsert(record.clone()));
        }
        Ok(changes.records)
    }

    /// Legacy full frames may contain only the dirty attempts. Preserve the
    /// earlier keys and ignore delayed checkpoints as the SQL projection does.
    pub(crate) fn apply_usage_upserts(&mut self, records: &[RequestUsageRecord]) {
        let ledger = &mut self.request_usage_records;
        for record in records {
            if let Some(old) = ledger.get(&record.key) {
                match should_update(old, record) {
                    Ok(true) => {}
                    Ok(false) => continue,
                    Err(error) => {
                        tracing::warn!(%error, "retaining prior reported usage during replay");
                        continue;
                    }
                }
            }
            ledger.upsert(record.clone());
        }
    }
}
