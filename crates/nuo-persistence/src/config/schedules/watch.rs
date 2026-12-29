//! Fixed, owner-selected sources for deferring unchanged patrols.

use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use url::{Host, Url};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Watch {
    pub max_deferrals: u32,
    #[serde(deserialize_with = "super::parse_tables")]
    pub sources: Vec<WatchSource>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WatchSource {
    pub domain: String,
    pub url: String,
}

impl Watch {
    pub(super) fn validate(&self, mut domains: HashSet<&str>) -> Result<(), &'static str> {
        if !(1..=24).contains(&self.max_deferrals) {
            return Err("team.watch.max_deferrals must be between 1 and 24");
        }
        if self.sources.len() != domains.len()
            || self
                .sources
                .iter()
                .any(|source| !domains.remove(source.domain.as_str()))
        {
            return Err("team.watch.sources must cover every scout domain exactly once");
        }
        let mut urls = HashSet::new();
        for source in &self.sources {
            let url = public_url(&source.url).ok_or(
                "team.watch requires a public HTTPS URL of at most 2048 bytes without credentials, a query or a fragment",
            )?;
            if !urls.insert(url) {
                return Err("team.watch.sources must have distinct URLs");
            }
        }
        Ok(())
    }
}

/// Canonicalize for comparison only. The Web transport still has to check
/// resolved addresses and redirects at request time.
pub(super) fn public_url(input: &str) -> Option<Url> {
    if input.len() > 2048
        || !input.bytes().all(|b| b.is_ascii_graphic())
        || input.contains(['\\', '?', '#', '"', '<', '>'])
    {
        return None;
    }
    // Reject inputs that a browser would silently repair, including empty
    // userinfo, a missing authority and an empty port.
    let authority = input.strip_prefix("https://")?.split('/').next()?;
    if authority.is_empty() || authority.contains(['@', '%']) || authority.ends_with(':') {
        return None;
    }
    for escape in input.split('%').skip(1) {
        let pair = escape.get(..2)?;
        if !pair.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let byte = u8::from_str_radix(pair, 16).ok()?;
        if byte.is_ascii_control() || byte == b'\\' {
            return None;
        }
    }
    let mut url = Url::parse(input).ok()?;
    if url.port() == Some(0) {
        return None;
    }
    match url.host()? {
        Host::Ipv4(ip) if ip.octets()[0] != 0 && netune_egress::is_public_ip(ip.into()) => {}
        Host::Ipv6(ip) if netune_egress::is_public_ip(ip.into()) => {}
        Host::Domain(host) => {
            let name = host.strip_suffix('.').unwrap_or(host);
            if !public_name(name) {
                return None;
            }
            if host != name {
                let normalized = name.to_owned();
                url.set_host(Some(&normalized)).ok()?;
            }
        }
        _ => return None,
    }
    Some(url)
}

fn public_name(name: &str) -> bool {
    name.len() <= 253
        && name.contains('.')
        && ![".localhost", ".local", ".internal", ".home.arpa"]
            .iter()
            .any(|suffix| name.ends_with(suffix))
        && name != "home.arpa"
        && name.split('.').all(|label| {
            (1..=63).contains(&label.len())
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}
