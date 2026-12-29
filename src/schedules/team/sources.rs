//! Owner-visible signals about citation diversity. Different hosts can
//! repeat the same material. These counts establish neither independence
//! nor truth and do not participate in approval or allocation.
use super::{Board, Outcome, Subject};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::BTreeSet, net::Ipv6Addr};

pub(super) fn view(board: &Board) -> Value {
    Value::Object(
        board
            .subjects
            .iter()
            .map(|(key, subject)| (key.clone(), signals(subject)))
            .collect(),
    )
}

// Match the parser used to validate findings. Compare literal hosts locally,
// ignoring port, case and a final DNS root dot. Keep URLs and hosts private.
fn host(url: &str) -> Option<String> {
    normalized_host(&url.parse().ok()?)
}

pub(in crate::schedules::team) fn normalized_host(uri: &http::Uri) -> Option<String> {
    let name = uri.host()?;
    if let Some(ip) = name.strip_prefix('[').and_then(|n| n.strip_suffix(']')) {
        return Some(ip.parse::<Ipv6Addr>().ok()?.to_canonical().to_string());
    }
    Some(name.trim_end_matches('.').to_ascii_lowercase())
}

#[derive(Default)]
struct Counts {
    surveyed: usize,
    supporting: usize,
    rejected: usize,
    urls: usize,
    hosts: usize,
}

fn counts(subject: &Subject) -> Counts {
    let accepted = subject.accepted();
    let mut domains = BTreeSet::new();
    let mut urls = BTreeSet::new();
    let mut supporting = 0;
    let mut rejected = 0;
    // The denominator is the initial domains reporting this key in this
    // cycle. Empty surveys and checks cannot add a citation. Without an
    // accepted conclusion all domains remain unassessed, so both counts are 0.
    for claim in &subject.claims {
        if !claim.survey || !domains.insert(&claim.domain) {
            continue;
        }
        let Some(conclusion) = accepted else { continue };
        if claim.finding.summary == conclusion.summary {
            supporting += 1;
            urls.insert(claim.finding.url.as_str());
        } else {
            rejected += 1;
        }
    }

    // Compare summaries first so a dissenting source cannot increase the
    // diversity of support. Each citation after the first exact URL repeats it.
    let hosts: BTreeSet<_> = urls.iter().filter_map(|url| host(url)).collect();
    Counts {
        surveyed: domains.len(),
        supporting,
        rejected,
        urls: urls.len(),
        hosts: hosts.len(),
    }
}

/// Totals cover initial survey observations only. Multiple URLs on a
/// single key can explain several observations but only one multi-host key.
#[derive(Default, Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::schedules::team) struct Totals {
    observations: usize,
    matching: usize,
    dissenting: usize,
    unresolved: usize,
    repeated_urls: usize,
    multi_host_keys: usize,
    dismissed_leads: usize,
}

impl Totals {
    pub(in crate::schedules::team) fn from_board(board: &Board) -> Self {
        let mut t = Self {
            dismissed_leads: board.dismissed_leads.values().sum(),
            ..Self::default()
        };
        for subject in board.subjects.values() {
            let c = counts(subject);
            t.observations += c.surveyed;
            t.matching += c.supporting;
            t.dissenting += c.rejected;
            t.unresolved += c.surveyed - c.supporting - c.rejected;
            t.repeated_urls += c.supporting - c.urls;
            t.multi_host_keys += usize::from(c.hosts > 1);
        }
        t
    }

    pub(in crate::schedules::team) fn valid(&self, domains: usize) -> bool {
        let max = domains * super::super::contract::MAX_ITEMS;
        self.observations <= max
            && self.matching <= self.observations
            && self.dissenting <= self.observations - self.matching
            && self.unresolved == self.observations - self.matching - self.dissenting
            && self.repeated_urls <= self.matching.saturating_sub(1)
            && self.multi_host_keys <= (self.matching - self.repeated_urls) / 2
            && self.dismissed_leads <= max
    }
}

fn signals(subject: &Subject) -> Value {
    let Counts {
        surveyed,
        supporting,
        rejected,
        urls,
        hosts,
    } = counts(subject);
    let diversity = match (supporting, urls, hosts) {
        (0, _, _) => "none",
        (1, _, _) => "single_domain",
        (_, 1, _) => "same_url",
        (_, _, 1) => "same_host",
        (_, _, 2..) => "multiple_hosts",
        _ => "unknown",
    };
    let review = match &subject.review {
        None => "none",
        Some(check) if check.outcome != Outcome::Succeeded => "failed",
        Some(check) if check.result.is_some() => "resolved",
        Some(_) => "inconclusive",
    };
    json!({
        "survey_domains": surveyed,
        "supporting_domains": supporting,
        "rejected_domains": rejected,
        "distinct_urls": urls,
        "distinct_hosts": hosts,
        "repeated_urls": supporting - urls,
        "diversity": diversity,
        "independence": "unknown",
        "disagreement": subject.disputed(),
        "unresolved": subject.accepted().is_none(),
        "review": review,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schedules::{
        team::{Reply, Settlement, Turn, Work},
        tracking::{Finding, Priority},
    };
    use jiff::Timestamp;

    const URL: &str = "https://private.example.org/report?ref=internal";

    fn finding(summary: &str, url: &str) -> Finding {
        let mut finding = Finding {
            key: "release".into(),
            summary: summary.into(),
            url: url.into(),
            priority: Priority::Normal,
        };
        finding.normalize().unwrap();
        finding
    }

    fn settled(work: Work, reply: Option<Reply>) -> Turn {
        Turn {
            work,
            started: Timestamp::MIN,
            settled: Some(Settlement {
                finished: Timestamp::MIN,
                outcome: if reply.is_some() {
                    Outcome::Succeeded
                } else {
                    Outcome::Failed
                },
                error: reply.is_none().then(|| "private failure".into()),
                reply,
                usage: None,
            }),
        }
    }

    fn survey(domain: &str, summary: &str, url: &str) -> Turn {
        settled(
            Work::Survey {
                domain: domain.into(),
            },
            Some(Reply::Survey {
                findings: vec![finding(summary, url)],
                leads: vec![],
            }),
        )
    }

    fn review(reply: Option<Reply>) -> Turn {
        settled(
            Work::Verify {
                key: "release".into(),
            },
            reply,
        )
    }

    #[test]
    fn projection_counts_only_initial_domains_and_discloses_no_source_text() {
        assert_eq!(view(&Board::default()), json!({}));
        let board = Board::from_turns(&[
            survey("compiler", "private research", URL),
            settled(
                Work::Survey {
                    domain: "cargo".into(),
                },
                Some(Reply::Survey {
                    findings: vec![],
                    leads: vec![],
                }),
            ),
            settled(
                Work::Follow {
                    domain: "cargo".into(),
                    key: "release".into(),
                },
                Some(Reply::Check {
                    findings: vec![finding("private research", "https://other.example/")],
                }),
            ),
        ]);
        assert_eq!(
            view(&board),
            json!({"release":{
                "survey_domains":1, "supporting_domains":1, "rejected_domains":0,
                "distinct_urls":1, "distinct_hosts":1, "repeated_urls":0,
                "diversity":"single_domain", "independence":"unknown",
                "disagreement":false, "unresolved":false, "review":"none"
            }})
        );
    }

    #[test]
    fn repeated_urls_and_distinct_hosts_are_separate_signals() {
        for (third, diversity, urls, hosts) in [
            (URL, "same_url", 1, 1),
            ("http://PRIVATE.example.org.:8080/other", "same_host", 2, 1),
            ("https://news.example.org/report", "multiple_hosts", 2, 2),
        ] {
            let board = Board::from_turns(&[
                survey("a", "release today", URL),
                survey("b", "release   today", URL),
                survey("c", "release today", third),
            ]);
            let data = &view(&board)["release"];
            assert_eq!(data["diversity"], diversity);
            assert_eq!(data["distinct_urls"], urls);
            assert_eq!(data["distinct_hosts"], hosts);
            assert_eq!(data["supporting_domains"], 3);
            assert_eq!(data["repeated_urls"], 3 - urls);
            assert_eq!(data["independence"], "unknown");
        }
        assert_eq!(
            host("https://[2001:db8::1]/"),
            host("http://[2001:0db8:0:0::1]:81/a")
        );
        assert_eq!(
            host("http://[::ffff:192.0.2.1]/").as_deref(),
            Some("192.0.2.1")
        );
    }

    #[test]
    fn disagreement_has_no_rejected_claim_until_a_review_reaches_a_conclusion() {
        let mut turns = vec![
            survey("a", "first", URL),
            survey("b", "second", "https://other.example/"),
        ];
        for (check, expected) in [
            (None, "none"),
            (Some(review(None)), "failed"),
            (
                Some(review(Some(Reply::Check { findings: vec![] }))),
                "inconclusive",
            ),
        ] {
            turns.truncate(2);
            turns.extend(check);
            let data = &view(&Board::from_turns(&turns))["release"];
            assert_eq!(data["review"], expected);
            assert_eq!(data["survey_domains"], 2);
            assert_eq!(data["disagreement"], true);
            assert_eq!(data["unresolved"], true);
            assert_eq!(data["supporting_domains"], 0);
            assert_eq!(data["rejected_domains"], 0);
            assert_eq!(data["diversity"], "none");
        }
        for (summary, support) in [("first", 1), ("correction", 0)] {
            turns.truncate(2);
            turns.push(review(Some(Reply::Check {
                findings: vec![finding(summary, "https://reviewer.example/")],
            })));
            let data = &view(&Board::from_turns(&turns))["release"];
            assert_eq!(data["review"], "resolved");
            assert_eq!(data["disagreement"], true);
            assert_eq!(data["unresolved"], false);
            assert_eq!(data["supporting_domains"], support);
            assert_eq!(data["distinct_hosts"], support);
            assert_eq!(data["rejected_domains"], 2 - support);
        }
    }

    #[test]
    fn historical_evidence_can_require_review_without_a_new_survey_source() {
        let mut subject = Subject {
            prior: Some(finding("old", URL)),
            ..Default::default()
        };
        let data = signals(&subject);
        assert_eq!(data["survey_domains"], 0);
        assert_eq!(data["diversity"], "none");
        assert_eq!(data["disagreement"], false);
        assert_eq!(data["unresolved"], true);
        subject.unresolved = Some([finding("old", URL), finding("new", URL)]);
        assert_eq!(signals(&subject)["disagreement"], true);
    }
}
