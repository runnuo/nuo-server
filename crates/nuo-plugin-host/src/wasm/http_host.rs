//! Capability-gated HTTP egress for Provider Plugin WASM hooks.
//!
//! Enforces:
//! - Only `http://` and `https://` schemes
//! - Host must match `allow_domains` on initial request AND every redirect hop
//!   (enforced inside [`PluginDnsResolver`])
//! - SSRF protection via `netune::is_public_ip` (private/loopback IPs rejected
//!   unless explicitly allowlisted as `localhost` / `127.0.0.1` / `::1`)
//! - Optional host-side credential injection (`use_connection_auth = true`) so
//!   Provider Plugins can make authenticated control-plane calls without ever
//!   seeing the raw API key or OAuth bearer token in guest memory
//! - Streaming response body cap (`MAX_HTTP_RESPONSE_BYTES`) and timeout

use std::collections::BTreeMap;
use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::time::Duration;

use bytes::Bytes;
use http::Method;
use netune::{Client, ClientConfig, DnsResolver, NetError, RequestHead, SystemResolver, Target};
use nuo_protocol::{HttpVersion, ProviderPermissions, TransportProfile};
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

const MAX_HTTP_RESPONSE_BYTES: usize = 2 * 1024 * 1024;
const HTTP_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_REDIRECTS: u8 = 5;

/// Capability-gated HTTP egress policy for a single WASM sandbox execution.
#[derive(Debug, Clone)]
pub(crate) struct HttpEgressPolicy {
    pub allow_domains: Vec<String>,
    pub user_agent: String,
    /// Optional `(header_name, header_value)` injected by the host when a
    /// Provider Plugin sets `use_connection_auth: true` on `http_request`.
    pub injected_auth: Option<(String, String)>,
    /// Vendor-neutral `netune` transport profile for this plugin's HTTP egress.
    pub transport_profile: TransportProfile,
}

impl HttpEgressPolicy {
    pub(crate) fn for_provider(
        permissions: &ProviderPermissions,
        user_agent: Option<&str>,
        injected_auth: Option<(String, String)>,
        transport_profile: TransportProfile,
    ) -> Self {
        Self {
            allow_domains: permissions.allow_domains.clone(),
            // The plugin's declared identity wins. Only an undeclared
            // `user_agent` falls back to the honest host agent, so a plugin can
            // never present the host's fingerprint to its own backend by
            // omission — it presents either its declaration or a plainly
            // non-provider one.
            user_agent: user_agent
                .map(|ua| ua.trim().to_string())
                .filter(|ua| !ua.is_empty())
                .unwrap_or_else(|| "nuo-provider-plugin/1.0".to_string()),
            injected_auth,
            transport_profile,
        }
    }

    pub(crate) fn admits_domain(&self, host: &str) -> bool {
        let host = host.trim().to_ascii_lowercase();
        if host.is_empty() {
            return false;
        }
        self.allow_domains.iter().any(|pattern| {
            let pat = pattern.trim().to_ascii_lowercase();
            if let Some(suffix) = pat.strip_prefix("*.") {
                host.len() > suffix.len() + 1
                    && host.ends_with(suffix)
                    && host.as_bytes()[host.len() - suffix.len() - 1] == b'.'
            } else {
                host == pat
            }
        })
    }

    fn is_explicitly_allowed_loopback(&self, host: &str) -> bool {
        let lower = host.trim().to_ascii_lowercase();
        matches!(lower.as_str(), "localhost" | "127.0.0.1" | "::1")
            && self
                .allow_domains
                .iter()
                .any(|d| d.trim().eq_ignore_ascii_case(&lower))
    }
}

#[derive(Debug, Deserialize)]
pub(crate) struct PluginHttpRequest {
    #[serde(default = "default_method")]
    pub method: String,
    pub url: String,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default)]
    pub body: Option<String>,
    /// Provider Plugins only: ask the host to inject the connection's active
    /// credential header so the guest never handles the raw secret.
    #[serde(default)]
    pub use_connection_auth: bool,
}

fn default_method() -> String {
    "GET".to_string()
}

#[derive(Debug, Serialize)]
pub(crate) struct PluginHttpResponse {
    pub status: u16,
    pub headers: BTreeMap<String, String>,
    pub body: String,
}

#[derive(Debug)]
pub(crate) enum HttpHostError {
    Denied,
    InvalidInput,
    Io,
    Cancelled,
    Timeout,
}

#[derive(Debug)]
struct PluginDnsResolver {
    policy: HttpEgressPolicy,
}

impl DnsResolver for PluginDnsResolver {
    fn resolve<'a>(
        &'a self,
        host: &'a str,
        port: u16,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<SocketAddr>, NetError>> + Send + 'a>> {
        let policy = self.policy.clone();
        Box::pin(async move {
            if !policy.admits_domain(host) {
                return Err(NetError::Security(format!(
                    "host '{host}' is not admitted by plugin permissions.allow_domains"
                )));
            }
            let allow_loopback = policy.is_explicitly_allowed_loopback(host);
            let addrs = SystemResolver.resolve(host, port).await?;
            let filtered: Vec<SocketAddr> = addrs
                .into_iter()
                .filter(|addr| {
                    netune::is_public_ip(addr.ip()) || (allow_loopback && addr.ip().is_loopback())
                })
                .collect();
            if filtered.is_empty() {
                return Err(NetError::Security(format!(
                    "resolved addresses for '{host}' blocked by SSRF policy"
                )));
            }
            Ok(filtered)
        })
    }
}

pub(crate) async fn execute_http_request(
    req: PluginHttpRequest,
    policy: HttpEgressPolicy,
    cancel_token: CancellationToken,
    call_deadline: tokio::time::Instant,
) -> Result<PluginHttpResponse, HttpHostError> {
    if cancel_token.is_cancelled() {
        return Err(HttpHostError::Cancelled);
    }
    if !req.url.starts_with("http://") && !req.url.starts_with("https://") {
        return Err(HttpHostError::Denied);
    }
    let method = Method::from_bytes(req.method.trim().to_ascii_uppercase().as_bytes())
        .map_err(|_| HttpHostError::InvalidInput)?;
    let (mut target, path) = Target::from_url(&req.url).map_err(|_| HttpHostError::InvalidInput)?;

    let host = extract_authority_host(&target.authority);
    if !policy.admits_domain(host) {
        return Err(HttpHostError::Denied);
    }

    let injected_auth = if req.use_connection_auth {
        policy.injected_auth.clone()
    } else {
        None
    };

    if let Some(ref tls) = policy.transport_profile.tls_profile {
        target = target.with_tls_profile(tls.as_str());
    }
    if let Some(ref h1) = policy.transport_profile.h1_profile {
        target = target.with_h1_profile(h1.as_str());
    }

    let enable_http2 = policy.transport_profile.http_version != HttpVersion::Http1Only;
    let mut config = ClientConfig::default()
        .with_user_agent(policy.user_agent.clone())
        .with_enable_http2(enable_http2)
        .with_max_redirects(MAX_REDIRECTS);
    if !enable_http2 {
        config = config.with_accept_encoding_gzip(true);
    }
    let client = Client::builder()
        .config(config)
        .dns_resolver(PluginDnsResolver { policy })
        .build();

    let mut head = RequestHead::new(method, path);
    for (k, v) in &req.headers {
        head = head.with_header(k.as_str(), v.as_str());
    }
    if let Some((auth_name, auth_val)) = injected_auth {
        head = head.with_header(auth_name.as_str(), auth_val.as_str());
    }
    let body = req.body.map(Bytes::from);
    let http_deadline = tokio::time::Instant::now() + HTTP_TIMEOUT;
    let deadline = http_deadline.min(call_deadline);

    let mut response = tokio::select! {
        biased;
        () = cancel_token.cancelled() => return Err(HttpHostError::Cancelled),
        res = tokio::time::timeout_at(deadline, client.request(&target, head, body)) => {
            res.map_err(|_| HttpHostError::Timeout)?
                .map_err(|err| match err.error() {
                    NetError::Security(_) => HttpHostError::Denied,
                    _ => HttpHostError::Io,
                })?
        }
    };

    let status = response.head.status.as_u16();
    let mut headers = BTreeMap::new();
    for (name, val) in response.head.headers.iter() {
        if let Ok(s) = val.to_str() {
            headers.insert(name.as_str().to_string(), s.to_string());
        }
    }

    let mut collected = Vec::new();
    loop {
        let chunk = tokio::select! {
            biased;
            () = cancel_token.cancelled() => return Err(HttpHostError::Cancelled),
            res = tokio::time::timeout_at(deadline, response.body.next_chunk()) => {
                res.map_err(|_| HttpHostError::Timeout)?
                    .map_err(|_| HttpHostError::Io)?
            }
        };
        let Some(chunk) = chunk else {
            break;
        };
        if collected.len().saturating_add(chunk.len()) > MAX_HTTP_RESPONSE_BYTES {
            return Err(HttpHostError::Io);
        }
        collected.extend_from_slice(&chunk);
    }

    Ok(PluginHttpResponse {
        status,
        headers,
        body: String::from_utf8_lossy(&collected).into_owned(),
    })
}

fn extract_authority_host(authority: &str) -> &str {
    if let Some(rest) = authority.strip_prefix('[') {
        rest.split(']').next().unwrap_or(authority)
    } else {
        authority.split(':').next().unwrap_or(authority)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A plugin's own egress calls (catalog, quota, credential exchange) are
    /// part of that surface's identity. Presenting the host's agent there would
    /// leak a fingerprint the surface never declared, so the declaration wins
    /// and an undeclared one falls back to a plainly non-provider agent instead
    /// of borrowing someone else's.
    #[test]
    fn provider_egress_identity_is_the_plugins_declaration() {
        let permissions = ProviderPermissions::default();
        let standard = TransportProfile::STANDARD;

        let declared = HttpEgressPolicy::for_provider(
            &permissions,
            Some("brand/cli/1.0 (os_type=linux)"),
            None,
            standard.clone(),
        );
        assert_eq!(declared.user_agent, "brand/cli/1.0 (os_type=linux)");

        let undeclared = HttpEgressPolicy::for_provider(&permissions, None, None, standard.clone());
        assert_eq!(undeclared.user_agent, "nuo-provider-plugin/1.0");

        // Whitespace-only is not a declaration.
        let blank = HttpEgressPolicy::for_provider(&permissions, Some("   "), None, standard);
        assert_eq!(blank.user_agent, "nuo-provider-plugin/1.0");
    }
}
