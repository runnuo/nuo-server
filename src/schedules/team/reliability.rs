//! A bounded history of agreement with independent reviewers. These signals
//! rank possible investigations. They never grant authority or prove a claim.
use super::{Board, Outcome, sources::normalized_host};
use crate::schedules::team::knowledge::Fact;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::BTreeMap, net::IpAddr};

const WINDOW: u64 = 32;
const MAX_HOSTS: usize = 64;
// At most 32 claims, including two or more scouts and the report. Each
// reviewer can judge one key per claim. Up to eight scouts can cite three
// sources apiece. Each subsequent claim adds at most one more source.
const MAX_REVIEWS: u16 = 32 - 2 - 1;
const MAX_SIGNALS: u16 = 8 * 3 + (32 - 8 - 1);

fn canonical(host: &str) -> bool {
    if let Ok(ip) = host.parse::<IpAddr>() {
        return ip.to_canonical().to_string() == host;
    }
    host.len() <= 253
        && !host.bytes().all(|b| b.is_ascii_digit() || b == b'.')
        && host.split('.').all(|label| {
            (1..=63).contains(&label.len())
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
}

pub(in crate::schedules::team) fn host_id(url: &str) -> Option<String> {
    let uri = url.parse::<http::Uri>().ok()?;
    let authority = uri.authority()?.as_str();
    let name = uri.host()?;
    if !matches!(uri.scheme_str(), Some("http" | "https"))
        || authority.contains('@')
        || name.ends_with("..")
        || (authority != name && uri.port_u16().is_none_or(|port| port == 0))
    {
        return None;
    }
    let host = normalized_host(&uri)?;
    canonical(&host).then_some(host)
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Sample {
    cycle: u64,
    confirmed: u8,
    contradicted: u8,
    reaffirmed: u8,
    corrected: u8,
}

impl Sample {
    fn count(&self) -> u16 {
        u16::from(self.confirmed)
            + u16::from(self.contradicted)
            + u16::from(self.reaffirmed)
            + u16::from(self.corrected)
    }
}

#[derive(Default, Serialize)]
struct Summary {
    confirmed: u16,
    contradicted: u16,
    reaffirmed: u16,
    corrected: u16,
    positive_cycles: u8,
    negative_cycles: u8,
    last_cycle: u64,
    score: i32,
}

impl Summary {
    fn from_samples(samples: &[Sample]) -> Self {
        let mut totals = Self::default();
        for sample in samples.iter().take(WINDOW as usize) {
            totals.last_cycle = sample.cycle;
            totals.confirmed += u16::from(sample.confirmed);
            totals.contradicted += u16::from(sample.contradicted);
            totals.reaffirmed += u16::from(sample.reaffirmed);
            totals.corrected += u16::from(sample.corrected);
            // Repetition across keys cannot amplify a vote. Mixed results
            // cancel within a cycle. A historical correction can reflect a
            // genuine change over time and has no directional weight.
            let positive = sample.confirmed > 0 || sample.reaffirmed > 0;
            let negative = sample.contradicted > 0;
            totals.positive_cycles += u8::from(positive && !negative);
            totals.negative_cycles += u8::from(negative && !positive);
        }
        let net = i32::from(totals.positive_cycles) - i32::from(totals.negative_cycles);
        totals.score = net.signum()
            * match net.abs() {
                0..=1 => 0,
                2..=4 => 1,
                _ => 2,
            };
        totals
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::schedules::team) struct Reliability {
    hosts: BTreeMap<String, Vec<Sample>>,
}

impl Reliability {
    pub(in crate::schedules::team) fn observe(
        &mut self,
        board: &Board,
        before: &BTreeMap<String, Fact>,
        cycle: u64,
    ) {
        if cycle == 0
            || self
                .hosts
                .values()
                .any(|v| v.last().is_some_and(|s| s.cycle >= cycle))
        {
            return;
        }
        self.hosts.retain(|_, samples| {
            samples.retain(|s| cycle.saturating_sub(s.cycle) < WINDOW);
            !samples.is_empty()
        });

        let mut samples = BTreeMap::<String, Sample>::new();
        for (key, subject) in &board.subjects {
            let Some(verdict) = subject
                .review
                .as_ref()
                .filter(|review| review.outcome == Outcome::Succeeded)
                .and_then(|review| review.result.as_ref())
                .filter(|finding| finding.key == *key)
            else {
                continue;
            };

            // A host that supplied conflicting statements on this key has
            // no unambiguous assessment. The reviewer cannot credit its own
            // citation. Confirmed discoveries already have a separate claim.
            let mut current = BTreeMap::<String, Option<&str>>::new();
            for claim in &subject.claims {
                let Some(host) = host_id(&claim.finding.url) else {
                    continue;
                };
                let statement = Some(claim.finding.summary.as_str());
                current
                    .entry(host)
                    .and_modify(|seen| {
                        if *seen != statement {
                            *seen = None;
                        }
                    })
                    .or_insert(statement);
            }
            // Prior observations are assessed only once, and only if there
            // is no fresh claim from the same host for this key.
            if let Some(fact) = before.get(key)
                && let Some(host) = host_id(&fact.current.url)
                && !current.contains_key(&host)
            {
                let sample = samples.entry(host).or_default();
                if fact.current.summary == verdict.summary {
                    sample.reaffirmed += 1;
                } else {
                    sample.corrected += 1;
                }
            }
            for (host, statement) in current {
                let Some(statement) = statement else { continue };
                let sample = samples.entry(host).or_default();
                if statement == verdict.summary {
                    sample.confirmed += 1;
                } else {
                    sample.contradicted += 1;
                }
            }
        }
        for (host, mut sample) in samples {
            sample.cycle = cycle;
            self.hosts.entry(host).or_default().push(sample);
        }
        // Evict the least recently observed. BTreeMap order breaks ties
        // deterministically across serialization and concurrent surveys.
        while self.hosts.len() > MAX_HOSTS {
            let Some(oldest) = self
                .hosts
                .iter()
                .min_by_key(|(_, samples)| samples.last().map(|s| s.cycle))
                .map(|(host, _)| host.clone())
            else {
                break;
            };
            self.hosts.remove(&oldest);
        }
    }

    pub(in crate::schedules::team) fn valid(&self, cycles: u64) -> bool {
        let mut signals = BTreeMap::<u64, (u16, u16)>::new();
        self.hosts.len() <= MAX_HOSTS
            && self.hosts.iter().all(|(host, samples)| {
                canonical(host)
                    && !samples.is_empty()
                    && samples.len() <= WINDOW as usize
                    && samples.windows(2).all(|pair| pair[0].cycle < pair[1].cycle)
                    && samples.iter().all(|s| {
                        if s.cycle == 0
                            || s.cycle > cycles
                            || cycles - s.cycle >= WINDOW
                            || !(1..=MAX_REVIEWS).contains(&s.count())
                        {
                            return false;
                        }
                        let (count, historical) = signals.entry(s.cycle).or_default();
                        *count += s.count();
                        *historical += u16::from(s.reaffirmed) + u16::from(s.corrected);
                        *count <= MAX_SIGNALS && *historical <= MAX_REVIEWS
                    })
            })
    }

    pub(in crate::schedules::team) fn score(&self, url: &str) -> i32 {
        host_id(url)
            .and_then(|host| self.hosts.get(&host))
            .map_or(0, |samples| Summary::from_samples(samples).score)
    }

    pub(in crate::schedules::team) fn view(&self) -> Value {
        let hosts: BTreeMap<_, _> = self
            .hosts
            .iter()
            .map(|(host, samples)| (host, Summary::from_samples(samples)))
            .collect();
        json!({"window_cycles":WINDOW, "hosts":hosts})
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Check, Finding, Priority};
    use super::*;
    use crate::schedules::team::{Record, Usage};
    use jiff::Timestamp;

    const SITE: &str = "https://news.example/item";
    const OTHER: &str = "https://other.example/story";
    const JUDGE: &str = "https://reviewer.example/decision";

    fn finding(key: &str, url: &str, summary: &str) -> Finding {
        Finding {
            key: key.into(),
            url: url.into(),
            summary: summary.into(),
            priority: Priority::Normal,
        }
    }

    fn review(board: &mut Board, key: &str, text: &str) {
        board.subjects.entry(key.into()).or_default().review = Some(Check {
            finished: Timestamp::MIN,
            outcome: Outcome::Succeeded,
            result: Some(finding(key, JUDGE, text)),
        });
    }

    fn previous(key: &str, url: &str) -> Fact {
        Fact {
            current: finding(key, url, "previous"),
            previous: None,
            domains: Default::default(),
            observed_at: Timestamp::MIN,
            verified_at: Timestamp::MIN,
            checked_at: Timestamp::MIN,
            needs_review: false,
        }
    }

    #[test]
    fn aliases_share_a_host_and_only_the_host_is_retained() {
        assert_eq!(
            host_id("https://[2001:0db8::1]:8443/").as_deref(),
            Some("2001:db8::1")
        );
        assert_eq!(
            host_id("http://[::ffff:192.0.2.1]/").as_deref(),
            Some("192.0.2.1")
        );
        for invalid in [
            "https://user@news.example/",
            "file://news.example/",
            "https://news.example../",
            "https://news.example:0/",
            "https://in_valid.example/",
            "https://999.0.0.1/",
        ] {
            assert_eq!(host_id(invalid), None);
        }
        let mut board = Board::default();
        let mut alias = finding(
            "k",
            "http://News.Example.:8080/private?q=hidden",
            "verified",
        );
        alias.priority = Priority::High;
        board.add("a", &alias, Timestamp::MIN, true);
        board.add("b", &finding("k", SITE, "verified"), Timestamp::MIN, true);
        board.add("c", &finding("k", OTHER, "incorrect"), Timestamp::MIN, true);
        review(&mut board, "k", "verified");
        let mut history = Reliability::default();
        for (cycle, expected) in [(1, 0), (2, 1), (3, 1), (4, 1), (5, 2), (6, 2)] {
            history.observe(&board, &Default::default(), cycle);
            assert!(history.valid(cycle));
            assert_eq!(history.score(SITE), expected);
            assert_eq!(history.score(&alias.url), expected);
            assert_eq!(history.score(OTHER), -expected);
            assert_eq!(history.score(JUDGE), 0);
        }
        let view = history.view();
        assert_eq!(view["hosts"]["news.example"]["confirmed"], 6);
        assert_eq!(view["hosts"]["other.example"]["contradicted"], 6);
        assert_eq!(view["hosts"].as_object().unwrap().len(), 2);
        for output in [view.to_string(), json!(history).to_string()] {
            for text in ["private", "hidden", "8080", "verified", "https://"] {
                assert!(!output.contains(text));
            }
        }
    }

    #[test]
    fn historical_corrections_are_neutral_and_fresh_observations_take_precedence() {
        let mut board = Board::default();
        let before = BTreeMap::from([
            ("old".into(), previous("old", SITE)),
            ("same".into(), previous("same", OTHER)),
            ("fresh".into(), previous("fresh", OTHER)),
        ]);
        board.add(
            "a",
            &finding("fresh", OTHER, "updated"),
            Timestamp::MIN,
            true,
        );
        review(&mut board, "fresh", "updated");
        review(&mut board, "same", "previous");
        review(&mut board, "old", "updated");
        let mut history = Reliability::default();
        history.observe(&board, &before, 1);
        let hosts = &history.view()["hosts"];
        assert_eq!(hosts["news.example"]["corrected"], 1);
        assert_eq!(hosts["news.example"]["negative_cycles"], 0);
        assert_eq!(hosts["other.example"]["confirmed"], 1);
        assert_eq!(hosts["other.example"]["reaffirmed"], 1);
        assert_eq!(hosts["other.example"]["corrected"], 0);
        assert_eq!(hosts["other.example"]["positive_cycles"], 1);
        assert_eq!(history.score(OTHER), 0);
    }

    #[test]
    fn inconclusive_and_missing_reviews_or_ambiguous_claims_cannot_move_the_score() {
        let mut board = Board::default();
        for key in ["missing", "empty", "failed", "ambiguous"] {
            board.add("a", &finding(key, SITE, "claim"), Timestamp::MIN, true);
        }
        review(&mut board, "empty", "claim");
        board
            .subjects
            .get_mut("empty")
            .unwrap()
            .review
            .as_mut()
            .unwrap()
            .result = None;
        review(&mut board, "failed", "claim");
        board
            .subjects
            .get_mut("failed")
            .unwrap()
            .review
            .as_mut()
            .unwrap()
            .outcome = Outcome::Failed;
        board.add(
            "b",
            &finding("ambiguous", SITE, "conflict"),
            Timestamp::MIN,
            true,
        );
        review(&mut board, "ambiguous", "claim");
        let mut history = Reliability::default();
        history.observe(&board, &Default::default(), 1);
        assert_eq!(history, Reliability::default());
        for key in ["one", "two", "three"] {
            board.add("a", &finding(key, SITE, "claim"), Timestamp::MIN, true);
            review(
                &mut board,
                key,
                if key == "one" { "opposite" } else { "claim" },
            );
        }
        for cycle in 2..=8 {
            history.observe(&board, &Default::default(), cycle);
        }
        assert_eq!(history.score(SITE), 0);
        let site = &history.view()["hosts"]["news.example"];
        assert_eq!(site["positive_cycles"], 0);
        assert_eq!(site["negative_cycles"], 0);
        assert_eq!(site["confirmed"], 14);
        assert_eq!(site["contradicted"], 7);
    }

    #[test]
    fn a_discovery_contributes_only_after_exact_confirmation() {
        let plan = serde_json::from_value(json!({
            "id":"test","session":"parent","role":"reviewer","prompt":"research",
            "team":{"scouts":[{"domain":"a","role":"explore"},{"domain":"b","role":"explore"}],
                "patrol":{"runs_per_cycle":5,"recheck_after_secs":120,
                    "planning":{"min_interval_secs":60,"max_interval_secs":120}},
                "exploration":{}},
            "every_secs":60,"tracking":{},"max_runs":5
        }))
        .unwrap();
        let now = Timestamp::from_second(123).unwrap();
        let mut record = Record::new(&plan, now);
        let discovery = json!({"findings":[finding("new", OTHER, "new direction")]});
        for (i, reply) in [
            json!({"findings":[finding("seed", SITE, "seed")],"leads":[]}),
            json!({"findings":[],"leads":[]}),
            discovery.clone(),
            discovery,
        ]
        .into_iter()
        .enumerate()
        {
            let (index, _) = record.claim_team(&plan, now).unwrap();
            record
                .finish_team(
                    index,
                    now,
                    Outcome::Succeeded,
                    reply.to_string(),
                    Some(Usage::default()),
                )
                .unwrap();
            let state = record.team.as_ref().unwrap();
            let mut history = Reliability::default();
            history.observe(&state.board(&state.turns), &Default::default(), 1);
            if i < 3 {
                assert_eq!(history, Reliability::default());
            } else {
                assert_eq!(history.view()["hosts"]["other.example"]["confirmed"], 1);
                assert_eq!(history.hosts.len(), 1);
            }
        }
    }

    #[test]
    fn replay_eviction_and_silent_cycles_respect_both_limits() {
        let mut history = Reliability::default();
        for cycle in 1..=33 {
            let mut board = Board::default();
            for n in 0..3 {
                let url = format!("https://s{cycle}-{n}.example");
                board.add("domain", &finding("k", &url, "same"), Timestamp::MIN, true);
            }
            board.add("other", &finding("k", SITE, "same"), Timestamp::MIN, true);
            review(&mut board, "k", "same");
            history.observe(&board, &Default::default(), cycle);
            let saved: Reliability = serde_json::from_value(json!(history)).unwrap();
            history.observe(&board, &Default::default(), cycle);
            assert_eq!(history, saved);
            assert!(history.valid(cycle));
        }
        assert_eq!(history.hosts.len(), MAX_HOSTS);
        assert_eq!(history.hosts["news.example"].len(), WINDOW as usize);
        assert!(!history.hosts.contains_key("s1-0.example"));
        assert!(history.hosts.contains_key("s33-0.example"));
        history.observe(&Board::default(), &Default::default(), 65);
        assert_eq!(history, Reliability::default());
    }

    #[test]
    fn malformed_checkpoints_reject_urls_impossible_counts_and_invalid_cycles() {
        let sample = Sample {
            cycle: 1,
            confirmed: 1,
            ..Default::default()
        };
        let mut h = Reliability {
            hosts: BTreeMap::from([("news.example".into(), vec![sample.clone()])]),
        };
        assert!(h.valid(32));
        assert!(!h.valid(0) && !h.valid(33));
        for host in [
            "News.Example",
            "news.example.",
            "news.example/a",
            "evil\nname",
            "a@b",
            "127.0.0.1:22",
            "::ffff:127.0.0.1",
        ] {
            h.hosts.insert(host.into(), vec![sample.clone()]);
            assert!(!h.valid(1));
            h.hosts.remove(host);
        }
        for bad in [
            vec![],
            vec![sample.clone(); 2],
            vec![Sample {
                cycle: 0,
                ..sample.clone()
            }],
            vec![Sample {
                confirmed: 0,
                ..sample.clone()
            }],
            vec![Sample {
                corrected: 255,
                ..sample.clone()
            }],
        ] {
            h.hosts.insert("test.org".into(), bad);
            assert!(!h.valid(1));
        }
        h.hosts = (0..48)
            .map(|n| (format!("h{n}"), vec![sample.clone()]))
            .collect();
        assert!(!h.valid(1));
        h.hosts = (0..65)
            .map(|n| {
                (
                    format!("h{n}"),
                    vec![Sample {
                        cycle: 1 + n % 2,
                        ..sample.clone()
                    }],
                )
            })
            .collect();
        assert!(!h.valid(2));
    }
}
