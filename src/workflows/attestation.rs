//! Host-side anti-forgery attestation for structured workflow reports.
//!
//! An untrusted WASM workflow may never forge a confirmed read receipt, claim
//! `quote_verified = true` for text not verbatim-verified by the host, or spoof
//! an earlier `evidence_cycle` to bypass receipt checks.

use nuo_app_sdk::{Event, Receipt, StructuredReport};
use nuo_protocol::plugin::report::{
    Conclusion, EvidenceRecord, EvidenceStatus, ReceiptStatus, ReportDiagnostic, WorkflowReport,
};
use std::collections::{BTreeSet, HashSet};

fn normalize_url(raw: &str) -> String {
    nuo_protocol::plugin::report::normalize_url(raw).unwrap_or_else(|| raw.to_owned())
}

fn convert_status(status: nuo_app_sdk::EvidenceStatus) -> EvidenceStatus {
    use nuo_app_sdk::EvidenceStatus as Src;
    match status {
        Src::Verified => EvidenceStatus::Verified,
        Src::Reported => EvidenceStatus::Reported,
        Src::Conflict => EvidenceStatus::Conflict,
        Src::Expired => EvidenceStatus::Expired,
        Src::Truncated => EvidenceStatus::Truncated,
        Src::Unverified => EvidenceStatus::Unverified,
        Src::Missing => EvidenceStatus::Missing,
    }
}

fn convert_receipt_status(status: nuo_app_sdk::ReceiptStatus) -> ReceiptStatus {
    use nuo_app_sdk::ReceiptStatus as Src;
    match status {
        Src::Confirmed => ReceiptStatus::Confirmed,
        Src::NotCalled => ReceiptStatus::NotCalled,
        Src::Truncated => ReceiptStatus::Truncated,
        Src::InvalidArticle => ReceiptStatus::InvalidArticle,
        Src::InvalidSequence => ReceiptStatus::InvalidSequence,
        Src::Missing => ReceiptStatus::Missing,
    }
}

fn convert_report(sr: StructuredReport) -> WorkflowReport {
    WorkflowReport {
        version: sr.version,
        cycle: sr.cycle,
        deferred: sr.deferred,
        review_required: sr.review_required,
        milestone: sr.milestone,
        summary: sr.summary,
        conclusions: sr
            .conclusions
            .into_iter()
            .map(|c| Conclusion {
                key: c.key,
                value: c.value,
                status: convert_status(c.status),
                changed: c.changed,
                evidence_cycle: c.evidence_cycle,
                reason: c.reason,
                evidence: c
                    .evidence
                    .into_iter()
                    .map(|e| EvidenceRecord {
                        source: e.source,
                        publisher: e.publisher,
                        url: e.url,
                        quote: e.quote,
                        quote_verified: e.quote_verified,
                        receipt_status: convert_receipt_status(e.receipt_status),
                        receipt_digest: e.receipt_digest,
                        observed_at: e.observed_at,
                        reason: e.reason,
                        owner_only: e.owner_only,
                    })
                    .collect(),
                owner_only: c.owner_only,
            })
            .collect(),
        diagnostics: sr
            .diagnostics
            .into_iter()
            .map(|d| ReportDiagnostic {
                status: convert_status(d.status),
                reason: d.reason,
                key: d.key,
                source: d.source,
                publisher: d.publisher,
                url: d.url,
                receipt_status: d.receipt_status.map(convert_receipt_status),
                observed_at: d.observed_at,
                owner_only: d.owner_only,
            })
            .collect(),
    }
}

/// Host-attested receipt and verbatim-quote index spanning the current cycle
/// (`event.results`) and previously committed structured reports (hot ledger +
/// any archived cycles explicitly cited).
struct AttestationIndex {
    current_reads: HashSet<(String, String)>,
    current_quotes: HashSet<(String, String, String)>,
    historical_reads: HashSet<(u64, String, String)>,
    historical_quotes: HashSet<(u64, String, String, String)>,
}

impl AttestationIndex {
    fn build(results: &[Receipt], prior_reports: &[&WorkflowReport]) -> Self {
        let mut current_reads = HashSet::new();
        let mut current_quotes = HashSet::new();
        for receipt in results {
            let Some(obs) = receipt.observation.as_ref() else {
                continue;
            };
            let url = normalize_url(&obs.url);
            current_reads.insert((url.clone(), obs.digest.clone()));
            if obs.quoted_fields.is_empty() {
                continue;
            }
            let Some(answer) = receipt.answer.as_deref() else {
                continue;
            };
            let Ok(serde_json::Value::Object(fields)) = serde_json::from_str(answer) else {
                continue;
            };
            for field in &obs.quoted_fields {
                if let Some(quote) = fields.get(field).and_then(serde_json::Value::as_str) {
                    current_quotes.insert((url.clone(), obs.digest.clone(), quote.to_owned()));
                }
            }
        }

        let mut historical_reads = HashSet::new();
        let mut historical_quotes = HashSet::new();
        for report in prior_reports {
            for conclusion in &report.conclusions {
                for record in &conclusion.evidence {
                    if record.receipt_status != ReceiptStatus::Confirmed {
                        continue;
                    }
                    let Some(digest) = record.receipt_digest.as_deref() else {
                        continue;
                    };
                    let url = normalize_url(&record.url);
                    historical_reads.insert((
                        conclusion.evidence_cycle,
                        url.clone(),
                        digest.to_owned(),
                    ));
                    if record.quote_verified
                        && let Some(quote) = record.quote.as_deref()
                    {
                        historical_quotes.insert((
                            conclusion.evidence_cycle,
                            url,
                            digest.to_owned(),
                            quote.to_owned(),
                        ));
                    }
                }
            }
        }

        Self {
            current_reads,
            current_quotes,
            historical_reads,
            historical_quotes,
        }
    }
}

/// The original report can have marked a conclusion as changed. A later
/// deferral may carry that same conclusion, never promote individual receipts
/// from a conflict, redate the observation, or publish withheld evidence.
fn verified_source(report: &WorkflowReport, source: &Conclusion) -> bool {
    source.status == EvidenceStatus::Verified
        && (source.evidence_cycle == report.cycle
            || (source.evidence_cycle < report.cycle && report.deferred && !source.changed))
}

fn carries_verified(candidate: &Conclusion, prior: &WorkflowReport) -> bool {
    prior.conclusions.iter().any(|source| {
        verified_source(prior, source)
            && source.evidence_cycle == candidate.evidence_cycle
            && source.key == candidate.key
            && source.value == candidate.value
            && source.reason == candidate.reason
            && source.owner_only == candidate.owner_only
            && source.evidence == candidate.evidence
    })
}

/// A hot report may carry only some of the conclusions from an older
/// cycle. Resolve missing keys individually, then deduplicate archive reads
/// by cycle. Matching a hot key only avoids I/O, never attests its value.
pub(crate) fn missing_historical_cycles<'a>(
    sr: &StructuredReport,
    event_cycle: u64,
    hot_reports: impl IntoIterator<Item = &'a WorkflowReport>,
) -> Vec<u64> {
    let hot: Vec<_> = hot_reports
        .into_iter()
        .filter(|r| r.cycle < event_cycle)
        .collect();
    let mut needed = BTreeSet::new();
    for c in &sr.conclusions {
        if !(1..event_cycle).contains(&c.evidence_cycle)
            || !c
                .evidence
                .iter()
                .any(|e| e.receipt_status == nuo_app_sdk::ReceiptStatus::Confirmed)
        {
            continue;
        }
        let covered = hot.iter().any(|r| {
            r.cycle == c.evidence_cycle
                || r.conclusions.iter().any(|prior| {
                    prior.evidence_cycle == c.evidence_cycle
                        && prior.key == c.key
                        && prior.status == convert_status(c.status)
                        && (prior.status != EvidenceStatus::Verified || verified_source(r, prior))
                })
        });
        if !covered {
            needed.insert(c.evidence_cycle);
        }
    }
    needed.into_iter().collect()
}

/// Validate bounds, status invariants, and inductive host attestation for every
/// `Confirmed` receipt and every `quote_verified = true` claim (both current
/// cycle and carried-forward historical cycles).
pub(crate) fn verify_structured_report(
    sr: StructuredReport,
    success: bool,
    event: &Event,
    prior_reports: &[&WorkflowReport],
) -> Result<WorkflowReport, &'static str> {
    let report = convert_report(sr);
    if report.cycle != event.cycle || report.validate().is_err() {
        return Err("Invalid structured report");
    }
    if !success
        && report.conclusions.iter().any(|c| {
            matches!(
                c.status,
                EvidenceStatus::Verified | EvidenceStatus::Reported
            )
        })
    {
        return Err("Failed cycle cannot commit verified or reported conclusions");
    }

    let index = AttestationIndex::build(&event.results, prior_reports);
    for conclusion in &report.conclusions {
        if conclusion.evidence_cycle < event.cycle && conclusion.status == EvidenceStatus::Verified
        {
            if !report.deferred
                || conclusion.changed
                || !prior_reports
                    .iter()
                    .any(|prior| prior.cycle < event.cycle && carries_verified(conclusion, prior))
            {
                return Err("Unattested historical verified conclusion in structured report");
            }
            continue;
        }
        for record in &conclusion.evidence {
            if record.receipt_status != ReceiptStatus::Confirmed {
                continue;
            }
            let Some(digest) = record.receipt_digest.as_deref() else {
                return Err("Missing digest on confirmed evidence record");
            };
            let url = normalize_url(&record.url);
            if conclusion.evidence_cycle == event.cycle {
                if !index
                    .current_reads
                    .contains(&(url.clone(), digest.to_owned()))
                {
                    return Err("Unattested read receipt in structured report");
                }
                if record.quote_verified {
                    let Some(quote) = record.quote.as_deref() else {
                        return Err("Unattested quote verification in structured report");
                    };
                    if !index
                        .current_quotes
                        .contains(&(url, digest.to_owned(), quote.to_owned()))
                    {
                        return Err("Unattested quote verification in structured report");
                    }
                }
            } else {
                if !index.historical_reads.contains(&(
                    conclusion.evidence_cycle,
                    url.clone(),
                    digest.to_owned(),
                )) {
                    return Err("Unattested historical read receipt in structured report");
                }
                if record.quote_verified {
                    let Some(quote) = record.quote.as_deref() else {
                        return Err(
                            "Unattested historical quote verification in structured report",
                        );
                    };
                    if !index.historical_quotes.contains(&(
                        conclusion.evidence_cycle,
                        url,
                        digest.to_owned(),
                        quote.to_owned(),
                    )) {
                        return Err(
                            "Unattested historical quote verification in structured report",
                        );
                    }
                }
            }
        }
    }
    Ok(report)
}
