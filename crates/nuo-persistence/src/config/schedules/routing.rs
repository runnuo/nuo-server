//! Owner-selected disclosure policy and ordered model routes for one workflow.
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use url::{Host, Url};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AppRouting {
    /// Classify the entire workflow, including data inherited from earlier steps.
    pub private: bool,
    /// Maximum USD nano-units per million tokens for each billable rate.
    pub max_nano_per_m: u64,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub fallback_on_rate_limit: bool,
    #[serde(deserialize_with = "super::parse_tables")]
    pub routes: Vec<AppRoute>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AppRoute {
    pub roles: Vec<String>,
    pub connection: String,
    pub provider: String,
    pub model: String,
    pub endpoint: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub allow_private: bool,
}

impl AppRouting {
    /// A role can have no eligible candidates. Never substitute the session default.
    pub fn candidates(&self, role: &str) -> impl Iterator<Item = &AppRoute> {
        self.routes.iter().filter(move |route| {
            (!self.private || route.allow_private) && route.roles.iter().any(|r| r == role)
        })
    }

    pub(super) fn validate(&self, roles: &HashSet<&String>) -> Result<(), &'static str> {
        if self.max_nano_per_m == 0 || !(1..=8).contains(&self.routes.len()) {
            return Err("app.routing requires a positive max_nano_per_m and 1–8 routes");
        }
        let mut covered = HashSet::new();
        let mut targets = HashSet::new();
        for route in &self.routes {
            if route.roles.is_empty()
                || route.roles.len() > roles.len()
                || route
                    .roles
                    .iter()
                    .enumerate()
                    .any(|(i, role)| !roles.contains(role) || route.roles[..i].contains(role))
            {
                return Err("route roles must be distinct members of the workflow");
            }
            covered.extend(&route.roles);
            if route.provider.len() > 128
                || !nuo_protocol::is_valid_provider_id(&route.provider)
                || !identifier(&route.connection, 128, b"-_.")
                || !identifier(&route.model, 256, b"-_.:/+@")
                || route
                    .model
                    .split('/')
                    .any(|part| matches!(part, "" | "." | ".."))
            {
                return Err("expected exact provider, connection and model identifiers");
            }
            // Connection lookup is case-insensitive. Spelling changes must not
            // turn a failed request into a second attempt on the same route.
            if !targets.insert((
                &route.provider,
                route.connection.to_ascii_lowercase(),
                &route.model,
            )) {
                return Err("app.routing requires distinct provider, connection and model tuples");
            }
            if !valid_provider_endpoint(&route.endpoint) {
                return Err("route endpoint must be an exact HTTPS or loopback HTTP base URL");
            }
        }
        if covered != *roles {
            return Err("app.routing must cover every workflow role");
        }
        Ok(())
    }
}

fn identifier(value: &str, max: usize, punctuation: &[u8]) -> bool {
    value.len() <= max
        && value
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || punctuation.contains(&b))
}

/// Base URLs have a literal authority and plain path segments. Reject browser
/// repairs (empty userinfo, shorthand IPs, dot segments) before pinning a target.
pub fn valid_provider_endpoint(input: &str) -> bool {
    if input.len() > 2048
        || !input
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b":/[]-._~".contains(&b))
    {
        return false;
    }
    let Some((scheme @ ("https" | "http"), target)) = input.split_once("://") else {
        return false;
    };
    let mut parts = target.split('/');
    let Some(authority) = parts
        .next()
        .filter(|host| !host.is_empty() && !host.ends_with(':'))
    else {
        return false;
    };
    if parts.any(|s| matches!(s, "." | "..") || s.contains(['[', ']', ':'])) {
        return false;
    }
    let Ok(url) = Url::parse(input) else {
        return false;
    };
    if url.port() == Some(0) {
        return false;
    }
    let (host, loopback) = match url.host() {
        Some(Host::Ipv4(ip)) => (ip.to_string(), ip.is_loopback()),
        Some(Host::Ipv6(ip)) => (format!("[{ip}]"), ip.is_loopback()),
        Some(Host::Domain(name))
            if name.len() <= 253
                && name
                    .split('.')
                    .all(|label| identifier(label, 63, b"-") && !label.ends_with('-')) =>
        {
            (name.to_owned(), false)
        }
        _ => return false,
    };
    let port = url.port_or_known_default().unwrap_or_default();
    (scheme == "https" || loopback)
        && (authority.eq_ignore_ascii_case(&host)
            || authority.eq_ignore_ascii_case(&format!("{host}:{port}")))
}

#[cfg(test)]
mod tests {
    use crate::config::{Schedule, ScheduleSettings};

    fn plan() -> String {
        format!(
            r#"[[schedules]]
id="audit"
session="owner"
role="explore"
prompt="Check the findings"
every_secs=600
max_runs=2
[schedules.app]
id="review"
sha256="{}"
state_version=1
max_tasks=3
delegates=["reviewer"]
max_cost_nano_usd=1000000
"#,
            "a".repeat(64)
        )
    }

    const ROUTING: &str = r#"[schedules.app.routing]
private=true
max_nano_per_m=10000000
[[schedules.app.routing.routes]]
roles=["explore","reviewer"]
connection="main"
provider="lab"
model="lab/mock-1"
endpoint="https://lab.example/v1"
[[schedules.app.routing.routes]]
roles=["explore"]
connection="local"
provider="lab-2"
model="mock-2"
endpoint="http://127.0.0.1:8800/v1"
allow_private=true
"#;

    #[test]
    fn owner_routing_round_trips_and_filters_private_steps() {
        let parse = |text: &str| {
            ScheduleSettings::parse_source(text)
                .unwrap()
                .schedules
                .remove(0)
        };
        let legacy = parse(&plan());
        assert!(!toml::to_string(&legacy).unwrap().contains("routing"));
        let mut schedule = parse(&(plan() + ROUTING));
        let encoded = toml::to_string(&schedule).unwrap();
        assert_eq!(toml::from_str::<Schedule>(&encoded).unwrap(), schedule);
        let routing = schedule.app.as_mut().unwrap().routing.as_mut().unwrap();
        assert!(!routing.fallback_on_rate_limit);
        assert!(!routing.routes[0].allow_private);
        assert_eq!(
            routing.candidates("explore").collect::<Vec<_>>(),
            [&routing.routes[1]]
        );
        assert!(routing.candidates("reviewer").next().is_none());
        routing.private = false;
        assert_eq!(
            routing.candidates("explore").collect::<Vec<_>>(),
            [&routing.routes[0], &routing.routes[1]]
        );
        assert_eq!(routing.candidates("reviewer").count(), 1);
        assert!(routing.candidates("stranger").next().is_none());
        let explicit = ROUTING
            .replace(
                "private=true\nmax_",
                "private=true\nfallback_on_rate_limit=true\nmax_",
            )
            .replace("127.0.0.1", "[::1]");
        let schedule = parse(&(plan() + &explicit));
        assert!(
            schedule
                .app
                .unwrap()
                .routing
                .unwrap()
                .fallback_on_rate_limit
        );

        let tracked = plan().replace("[schedules.app]", "tracking={}\n[schedules.app]");
        let follower = r#"[[schedules]]
id="watch"
session="owner"
role="explore"
prompt="Inspect changes"
on_change="audit"
"#;
        let private = tracked.clone() + ROUTING;
        let public = private.replacen("private=true", "private=false", 1);
        for source in [&tracked, &public] {
            assert!(ScheduleSettings::parse_source(&format!("{follower}{source}")).is_ok());
        }
        // Both text followers and app followers (which receive only keys)
        // would send data under a different workflow's provider grants.
        let app_follower = plan()
            .replace("id=\"audit\"", "id=\"watch\"")
            .replace("every_secs=600", "on_change=\"audit\"");
        let patrol = r#"[[schedules]]
id="scouts"
session="owner"
role="reviewer"
prompt="Inspect changes"
tracking={}
max_runs=3
every_secs=60
[schedules.team]
scouts=[{domain="a",role="explore"},{domain="b",role="explore"}]
[schedules.team.patrol]
runs_per_cycle=3
recheck_after_secs=1
[schedules.team.patrol.planning]
min_interval_secs=60
max_interval_secs=600
[schedules.team.exploration]
share_from="audit"
"#;
        for dependent in [follower, &app_follower, patrol] {
            let error =
                ScheduleSettings::parse_source(&format!("{dependent}{private}")).unwrap_err();
            assert!(error.contains("private workflow 'audit'"), "{error}");
        }
    }

    #[test]
    fn owner_routing_rejects_unbounded_or_ambiguous_targets() {
        let source = plan() + ROUTING;
        let reject =
            |text: String| assert!(ScheduleSettings::parse_source(&text).is_err(), "{text}");
        for (from, to) in [
            ("max_cost_nano_usd=1000000", ""),
            ("max_cost_nano_usd=1000000", "max_cost_nano_usd=0"),
            ("max_nano_per_m=10000000", "max_nano_per_m=0"),
            ("private=true\n", ""),
            ("private=true\n", "private=true\nallow_all=true\n"),
            ("allow_private=true", "allow_private=true\nredirect=true"),
            (r#"["explore","reviewer"]"#, "[]"),
            (r#"["explore","reviewer"]"#, r#"["explore"]"#),
            (r#"["explore"]"#, r#"["reviewer","reviewer"]"#),
            (r#"["explore"]"#, r#"["stranger"]"#),
            ("lab-2", "lab_*"),
            ("mock-2", "lab/*"),
            ("mock-2", "lab/../mock"),
            (r#""local""#, r#""bad\nname""#),
            (r#""local""#, r#""*""#),
        ] {
            reject(source.replacen(from, to, 1));
        }
        let header = "[[schedules.app.routing.routes]]";
        let (policy, routes) = source.split_once(header).unwrap();
        reject(format!("{policy}routes=[]"));
        reject(format!(
            "{policy}routes=[[[\"explore\"],\"a\",\"b\",\"c\",\"https://x\",false]]"
        ));
        let first = routes.split_once(header).unwrap().0;
        reject(format!("{source}{header}{}", first.replace("main", "MAIN")));
        let routes = (0..9)
            .map(|i| format!("{header}{}", first.replace("main", &format!("conn{i}"))))
            .collect::<Vec<_>>();
        assert!(
            ScheduleSettings::parse_source(&format!("{policy}{}", routes[..8].concat())).is_ok()
        );
        reject(format!("{policy}{}", routes.concat()));
        for bad in [
            "http://lab.example",
            "http://127.1",
            "http://localhost",
            "http://[::2]",
            "file:///tmp/mock",
            "https:///lab.example",
            "https://@lab.example",
            "https://user:pass@lab.example",
            "https://lab.example:0",
            "https://*.example",
            "https://lab.example/v1?q=1",
            "https://lab.example/v1#",
            "https://lab.example/%0a",
            "https://lab.example/../v1",
            "https://lab.example:bad",
        ] {
            reject(source.replace("https://lab.example/v1", bad));
        }
    }
}
