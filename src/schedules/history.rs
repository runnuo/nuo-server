//! Local owner retrieval, cross-cycle diff, and permission-filtered export
//! spanning hot ledger history and bounded cold-archive entries.
//!
//! Retention accounting and key selection use keys-only B-tree prefix scans so
//! `ManageWorkflow(View)` never deserializes cold archive values when the hot
//! window already satisfies `latest_diff`, and targeted `Diff`/`Export`/`Search`
//! operations read only the exact archive keys needed. Damaged cold-archive
//! entries are isolated and surfaced rather than blocking workflow management.

use super::{
    ledger::{ARCHIVE_LIMIT, ArchivedReport, HISTORY, Record, Report, archive_key, archive_prefix},
    setup,
    view::stored_record,
};
use nuo_persistence::config::{Schedule, ScheduleSettings};
use nuo_protocol::plugin::{
    history::{
        ExportFormat, HistoryOperation, HistoryQuery, HistoryResponse, HistoryRetention,
        WorkflowExport,
    },
    management::RunSummary,
    report::{EvidenceStatus, WorkflowReport, WorkflowReportDiff},
};
use serde_json::json;
use std::collections::{BTreeMap, HashMap};

const DEFAULT_SEARCH_LIMIT: usize = 20;
const MAX_SEARCH_LIMIT: usize = 50;
const MAX_EXPORT_RUNS: usize = 50;
const ARCHIVE_SCAN_BATCH: usize = 32;

const BASE_EXPORT_REDACTIONS: [&str; 6] = [
    "session_id",
    "credentials",
    "usage_and_cost",
    "internal_state",
    "owner_only_entries",
    "raw_text_reports",
];

/// Minimal storage boundary for cold archive index + point lookups (shared by
/// production SQLite snapshots and isolated unit tests).
pub(super) trait ArchiveStore {
    fn list_keys(&self, prefix: &str) -> Result<Vec<String>, String>;
    fn get_keys(&self, keys: Vec<String>) -> Result<HashMap<String, String>, String>;
}

struct LocalArchiveStore;

impl ArchiveStore for LocalArchiveStore {
    fn list_keys(&self, prefix: &str) -> Result<Vec<String>, String> {
        nuo_persistence::db::read_local_kv_keys_with_prefix(&nuo_host::paths::get(), prefix)
    }

    fn get_keys(&self, keys: Vec<String>) -> Result<HashMap<String, String>, String> {
        nuo_persistence::db::read_local_kv_keys(&nuo_host::paths::get(), keys)
    }
}

fn parse_archive_attempt(prefix: &str, key: &str) -> Option<u64> {
    let suffix = key.strip_prefix(prefix)?;
    if suffix.len() != 20 || !suffix.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let attempt = suffix.parse::<u64>().ok()?;
    (attempt > 0).then_some(attempt)
}

/// Keys-only index unifying hot `Record.history` and cold archive keys without
/// reading any cold archive value bytes until explicitly needed.
struct RetentionIndex<'a> {
    schedule: &'a str,
    hot: BTreeMap<u64, &'a Report>,
    archived_keys: BTreeMap<u64, String>,
    corrupt_count: usize,
}

impl<'a> RetentionIndex<'a> {
    fn open(
        schedule: &'a str,
        row: Option<&'a Record>,
        store: &dyn ArchiveStore,
    ) -> Result<Self, String> {
        let mut hot = BTreeMap::new();
        if let Some(r) = row {
            for report in &r.history {
                hot.entry(report.attempt.number).or_insert(report);
            }
        }
        let prefix = archive_prefix(schedule);
        let raw_keys = store.list_keys(&prefix)?;
        let mut archived_keys = BTreeMap::new();
        let mut corrupt_count = 0usize;
        for key in raw_keys {
            match parse_archive_attempt(&prefix, &key) {
                Some(attempt) if !hot.contains_key(&attempt) => {
                    archived_keys.insert(attempt, key);
                }
                Some(_) => {}
                None => {
                    tracing::warn!(schedule, %key, "ignoring malformed cold archive key");
                    corrupt_count += 1;
                }
            }
        }
        Ok(Self {
            schedule,
            hot,
            archived_keys,
            corrupt_count,
        })
    }

    fn retention(&self) -> HistoryRetention {
        let oldest_cycle = [
            self.hot.keys().next().copied(),
            self.archived_keys.keys().next().copied(),
        ]
        .into_iter()
        .flatten()
        .min();
        let newest_cycle = [
            self.hot.keys().next_back().copied(),
            self.archived_keys.keys().next_back().copied(),
        ]
        .into_iter()
        .flatten()
        .max();
        HistoryRetention {
            hot_limit: HISTORY,
            archive_limit: ARCHIVE_LIMIT,
            hot_count: self.hot.len(),
            archived_count: self.archived_keys.len(),
            corrupt_archived_count: self.corrupt_count,
            oldest_cycle,
            newest_cycle,
        }
    }

    fn attempts_desc_in_range(&self, from: Option<u64>, to: Option<u64>) -> Vec<u64> {
        let mut attempts: Vec<u64> = self
            .hot
            .keys()
            .chain(self.archived_keys.keys())
            .copied()
            .filter(|&n| from.is_none_or(|lo| n >= lo) && to.is_none_or(|hi| n <= hi))
            .collect();
        attempts.sort_unstable_by(|a, b| b.cmp(a));
        attempts.dedup();
        attempts
    }

    /// Fault-tolerant batch load of archived reports by attempt number.
    /// Damaged rows are skipped and recorded in `corrupt_count` rather than failing.
    fn load_archived_lenient(
        &mut self,
        store: &dyn ArchiveStore,
        attempts: &[u64],
    ) -> Result<BTreeMap<u64, Report>, String> {
        let pairs: Vec<(u64, String)> = attempts
            .iter()
            .filter_map(|&n| self.archived_keys.get(&n).map(|k| (n, k.clone())))
            .collect();
        if pairs.is_empty() {
            return Ok(BTreeMap::new());
        }
        let fetched = store.get_keys(pairs.iter().map(|(_, k)| k.clone()).collect())?;
        let mut out = BTreeMap::new();
        for (attempt, key) in pairs {
            let Some(raw) = fetched.get(&key) else {
                self.archived_keys.remove(&attempt);
                continue;
            };
            match ArchivedReport::parse(&key, raw) {
                Ok(parsed) => {
                    out.insert(attempt, parsed.report);
                }
                Err(error) => {
                    tracing::warn!(
                        schedule = self.schedule,
                        attempt,
                        %error,
                        "skipping damaged cold archived schedule report"
                    );
                    self.archived_keys.remove(&attempt);
                    self.corrupt_count += 1;
                }
            }
        }
        Ok(out)
    }

    /// Strict O(1) lookup for a single explicitly requested cycle (hot first,
    /// falling back to one exact archive key lookup).
    fn load_exact_strict(
        &self,
        store: &dyn ArchiveStore,
        attempt: u64,
    ) -> Result<Option<Report>, String> {
        if let Some(hot) = self.hot.get(&attempt) {
            return Ok(Some((*hot).clone()));
        }
        let key = archive_key(self.schedule, attempt);
        let fetched = store.get_keys(vec![key.clone()])?;
        let Some(raw) = fetched.get(&key) else {
            return Ok(None);
        };
        let parsed = ArchivedReport::parse(&key, raw)?;
        Ok(Some(parsed.report))
    }

    /// Compute the diff between the two newest structured reports, consulting
    /// the hot window first (0 cold reads in the common case) and reading cold
    /// keys newest-first in bounded batches only if hot has < 2 structured runs.
    fn latest_diff(
        &mut self,
        store: &dyn ArchiveStore,
    ) -> Result<Option<WorkflowReportDiff>, String> {
        let mut newest_two: Vec<WorkflowReport> = Vec::with_capacity(2);
        for report in self.hot.values().rev() {
            if let Some(sr) = &report.structured {
                newest_two.push(sr.clone());
                if newest_two.len() == 2 {
                    return Ok(Some(WorkflowReport::diff(&newest_two[1], &newest_two[0])));
                }
            }
        }
        let archived_desc: Vec<u64> = self.archived_keys.keys().rev().copied().collect();
        for chunk in archived_desc.chunks(8) {
            let loaded = self.load_archived_lenient(store, chunk)?;
            for &attempt in chunk {
                if let Some(sr) = loaded.get(&attempt).and_then(|r| r.structured.as_ref()) {
                    newest_two.push(sr.clone());
                    if newest_two.len() == 2 {
                        return Ok(Some(WorkflowReport::diff(&newest_two[1], &newest_two[0])));
                    }
                }
            }
        }
        Ok(None)
    }
}

/// Fast, fault-tolerant summary for `ManageWorkflow(Change::View)`:
/// keys-only retention accounting + hot-first `latest_diff` (0 cold value reads
/// whenever hot history has >= 2 structured runs) + explicit notices for any
/// skipped damaged cold rows.
pub(super) fn view_summary(
    id: &str,
    row: Option<&Record>,
) -> Result<(HistoryRetention, Option<WorkflowReportDiff>, Vec<String>), String> {
    view_summary_with_store(id, row, &LocalArchiveStore)
}

pub(super) fn view_summary_with_store(
    id: &str,
    row: Option<&Record>,
    store: &dyn ArchiveStore,
) -> Result<(HistoryRetention, Option<WorkflowReportDiff>, Vec<String>), String> {
    let mut index = RetentionIndex::open(id, row, store)?;
    let diff = index.latest_diff(store)?;
    let retention = index.retention();
    let mut notices = Vec::new();
    if retention.corrupt_archived_count > 0 {
        notices.push(format!(
            "Skipped {} damaged archived history entries",
            retention.corrupt_archived_count
        ));
    }
    Ok((retention, diff, notices))
}

fn to_run_summary(h: &Report) -> RunSummary {
    RunSummary {
        attempt: h.attempt.number,
        started: h.attempt.started,
        finished: h.finished,
        outcome: h.outcome,
        changes: h.changed,
        report: Some(h.detail.clone()),
        truncated: h.truncated,
        structured: h.structured.clone(),
    }
}

fn matches_content(report: &Report, key: Option<&str>, status: Option<EvidenceStatus>) -> bool {
    if key.is_none() && status.is_none() {
        return true;
    }
    let Some(sr) = &report.structured else {
        return false;
    };
    let conclusion_match = sr
        .conclusions
        .iter()
        .any(|c| key.is_none_or(|k| c.key == k) && status.is_none_or(|s| c.status == s));
    let diag_match = sr.diagnostics.iter().any(|d| {
        key.is_none_or(|k| d.key.as_deref() == Some(k)) && status.is_none_or(|s| d.status == s)
    });
    conclusion_match || diag_match
}

fn resolve_diff(
    index: &mut RetentionIndex<'_>,
    store: &dyn ArchiveStore,
    from_cycle: Option<u64>,
    to_cycle: Option<u64>,
) -> Result<WorkflowReportDiff, String> {
    match (from_cycle, to_cycle) {
        (None, None) => index
            .latest_diff(store)?
            .ok_or_else(|| "at least two structured runs are required to compute a diff".into()),
        (Some(from), Some(to)) => {
            if from >= to {
                return Err("from_cycle must be smaller than to_cycle".into());
            }
            let older_run = index
                .load_exact_strict(store, from)?
                .ok_or_else(|| format!("cycle {from} not found in retained history"))?;
            let newer_run = index
                .load_exact_strict(store, to)?
                .ok_or_else(|| format!("cycle {to} not found in retained history"))?;
            let older = older_run
                .structured
                .as_ref()
                .ok_or_else(|| format!("cycle {from} has no structured report"))?;
            let newer = newer_run
                .structured
                .as_ref()
                .ok_or_else(|| format!("cycle {to} has no structured report"))?;
            Ok(WorkflowReport::diff(older, newer))
        }
        _ => Err("specify both from_cycle and to_cycle or omit both".into()),
    }
}

fn build_export(
    index: &mut RetentionIndex<'_>,
    store: &dyn ArchiveStore,
    format: ExportFormat,
    cycle: Option<u64>,
    from_cycle: Option<u64>,
    to_cycle: Option<u64>,
    verified_only: bool,
) -> Result<(Option<WorkflowReportDiff>, WorkflowExport), String> {
    if cycle.is_some() && (from_cycle.is_some() || to_cycle.is_some()) {
        return Err("specify either cycle or a from_cycle/to_cycle range, not both".into());
    }
    if let (Some(lo), Some(hi)) = (from_cycle, to_cycle)
        && lo > hi
    {
        return Err("from_cycle cannot exceed to_cycle".into());
    }

    let mut truncated = false;
    let selected: Vec<Report> = if let Some(target) = cycle {
        index
            .load_exact_strict(store, target)?
            .into_iter()
            .collect()
    } else if from_cycle.is_some() || to_cycle.is_some() {
        let matching = index.attempts_desc_in_range(from_cycle, to_cycle);
        truncated = matching.len() > MAX_EXPORT_RUNS;
        let capped: Vec<u64> = matching.into_iter().take(MAX_EXPORT_RUNS).collect();
        let archived_needed: Vec<u64> = capped
            .iter()
            .copied()
            .filter(|n| !index.hot.contains_key(n))
            .collect();
        let loaded = index.load_archived_lenient(store, &archived_needed)?;
        capped
            .into_iter()
            .filter_map(|n| {
                index
                    .hot
                    .get(&n)
                    .map(|r| (*r).clone())
                    .or_else(|| loaded.get(&n).cloned())
            })
            .collect()
    } else {
        // Default: newest single retained run (hot first, falling back to newest valid archive).
        let mut latest = None;
        if let Some((_, hot)) = index.hot.iter().next_back() {
            latest = Some((*hot).clone());
        } else {
            let archived_desc: Vec<u64> = index.archived_keys.keys().rev().copied().collect();
            for chunk in archived_desc.chunks(8) {
                let loaded = index.load_archived_lenient(store, chunk)?;
                if let Some(found) = chunk.iter().find_map(|n| loaded.get(n).cloned()) {
                    latest = Some(found);
                    break;
                }
            }
        }
        latest.into_iter().collect()
    };

    if selected.is_empty() {
        return Err("no matching retained runs to export".into());
    }

    // Export strictly filters to validated, sanitized structured reports.
    // Raw unstructured text reports, session IDs, credentials, internal state,
    // cost/usage ledgers, and `owner_only` items are never exported.
    let mut sanitized: Vec<(Report, WorkflowReport)> = Vec::new();
    for run in selected.into_iter().rev() {
        if let Some(sr) = &run.structured {
            let clean = sr.sanitized_for_export(verified_only);
            if verified_only && clean.conclusions.is_empty() {
                continue;
            }
            sanitized.push((run, clean));
        }
    }
    if sanitized.is_empty() {
        return Err(if verified_only {
            "selected runs have no verified public conclusions eligible for export".into()
        } else {
            "selected runs have no structured public evidence report eligible for export".into()
        });
    }

    let diff = if sanitized.len() >= 2 {
        let first = &sanitized.first().ok_or("empty export")?.1;
        let last = &sanitized.last().ok_or("empty export")?.1;
        Some(WorkflowReport::diff(first, last).sanitized_for_export())
    } else {
        None
    };
    let cycles: Vec<u64> = sanitized.iter().map(|(r, _)| r.attempt.number).collect();
    let mut redacted: Vec<String> = BASE_EXPORT_REDACTIONS
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
    if verified_only {
        redacted.push("unverified_entries".into());
    }

    let schedule = index.schedule;
    let content = match format {
        ExportFormat::Markdown => {
            let mut doc = format!(
                "# Workflow Evidence Export — {}\n\n- **Cycles**: {}\n- **Redacted**: {}\n",
                schedule,
                cycles
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(", "),
                redacted.join(", ")
            );
            if truncated {
                doc.push_str(&format!(
                    "- **Truncated**: true (limited to newest {MAX_EXPORT_RUNS} matching runs)\n"
                ));
            }
            doc.push('\n');
            if let Some(d) = &diff {
                doc.push_str(&d.to_markdown(schedule));
                doc.push('\n');
            }
            for (run, sr) in &sanitized {
                doc.push_str(&sr.to_markdown(schedule, Some(run.finished), Some(run.outcome)));
                doc.push('\n');
            }
            doc
        }
        ExportFormat::Json => {
            let reports: Vec<_> = sanitized
                .iter()
                .map(|(run, sr)| {
                    json!({
                        "attempt": run.attempt.number,
                        "finished": run.finished,
                        "outcome": run.outcome,
                        "report": sr,
                    })
                })
                .collect();
            let payload = json!({
                "format": "nuo.workflow.export/1",
                "schedule": schedule,
                "cycles": cycles,
                "truncated": truncated,
                "redacted": redacted,
                "diff": diff,
                "reports": reports,
            });
            serde_json::to_string_pretty(&payload).map_err(|e| e.to_string())?
        }
    };

    Ok((
        diff,
        WorkflowExport {
            format,
            content,
            cycles,
            truncated,
            redacted,
        },
    ))
}

/// Execute a history query against an explicit [`ArchiveStore`] (shared by
/// production `query()` and parallel unit tests).
pub(super) fn execute_query_with_store(
    request: HistoryQuery,
    row: Option<&Record>,
    store: &dyn ArchiveStore,
) -> Result<String, String> {
    let mut index = RetentionIndex::open(&request.schedule, row, store)?;
    let mut runs = Vec::new();
    let mut diff = None;
    let mut export = None;

    match request.operation {
        HistoryOperation::Search {
            key,
            status,
            from_cycle,
            to_cycle,
            limit,
        } => {
            if let (Some(lo), Some(hi)) = (from_cycle, to_cycle)
                && lo > hi
            {
                return Err("from_cycle cannot exceed to_cycle".into());
            }
            let cap = limit.unwrap_or(DEFAULT_SEARCH_LIMIT);
            if !(1..=MAX_SEARCH_LIMIT).contains(&cap) {
                return Err(format!("limit must be between 1 and {MAX_SEARCH_LIMIT}"));
            }
            let unfiltered = key.is_none() && status.is_none();
            let attempts = index.attempts_desc_in_range(from_cycle, to_cycle);
            let mut pos = 0usize;
            while pos < attempts.len() && runs.len() < cap {
                let attempt = attempts[pos];
                if let Some(hot) = index.hot.get(&attempt) {
                    if matches_content(hot, key.as_deref(), status) {
                        runs.push(to_run_summary(hot));
                    }
                    pos += 1;
                    continue;
                }
                let batch_len = if unfiltered {
                    (cap - runs.len()).min(ARCHIVE_SCAN_BATCH)
                } else {
                    ARCHIVE_SCAN_BATCH
                };
                let mut batch = Vec::with_capacity(batch_len);
                while pos < attempts.len() && batch.len() < batch_len {
                    if index.hot.contains_key(&attempts[pos]) {
                        break;
                    }
                    batch.push(attempts[pos]);
                    pos += 1;
                }
                let loaded = index.load_archived_lenient(store, &batch)?;
                for n in batch {
                    if let Some(report) = loaded.get(&n)
                        && matches_content(report, key.as_deref(), status)
                    {
                        runs.push(to_run_summary(report));
                        if runs.len() == cap {
                            break;
                        }
                    }
                }
            }
        }
        HistoryOperation::Diff {
            from_cycle,
            to_cycle,
        } => {
            diff = Some(resolve_diff(&mut index, store, from_cycle, to_cycle)?);
        }
        HistoryOperation::Export {
            format,
            cycle,
            from_cycle,
            to_cycle,
            verified_only,
        } => {
            let (d, e) = build_export(
                &mut index,
                store,
                format,
                cycle,
                from_cycle,
                to_cycle,
                verified_only,
            )?;
            diff = d;
            export = Some(e);
        }
    }

    let retention = index.retention();
    let response = HistoryResponse {
        schedule: request.schedule,
        retention,
        runs,
        diff,
        export,
    };
    serde_json::to_string(&response).map_err(|e| e.to_string())
}

/// Execute a local owner history search, cross-cycle diff, or permission-filtered export.
pub(crate) fn query(request: HistoryQuery) -> Result<String, String> {
    if !Schedule::valid_topic(&request.schedule) {
        return Err("invalid plan ID".into());
    }
    let original = setup::source()?;
    let settings = ScheduleSettings::parse_source(&original)?;
    let configured = settings.schedules.iter().find(|p| p.id == request.schedule);
    let saved = stored_record(&request.schedule)?;
    let row = saved.as_ref();
    if configured.is_some_and(|p| p.app.is_none())
        || (configured.is_none() && row.and_then(|r| r.app.as_ref()).is_none())
    {
        return Err("unknown workflow".into());
    }

    execute_query_with_store(request, row, &LocalArchiveStore)
}
