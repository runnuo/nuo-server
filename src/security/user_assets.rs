//! User-plane external assets: the second half of the one trust ledger
//! ( `[INV-SEC-11]`).
//!
//! ## What this module replaced
//!
//! A user-level MCP server, a global hook, a role-scoped skill — each is an
//! external executable the *user* authored, so each needs a human decision
//! before it runs. That decision used to live in a second, parallel ledger
//! (`AssetAttestationLedger`) with its own key space
//! (`attestation:loc:<locator>`), its own six-variant status enum
//! (`AttestationStatus`), its own expiry constant, and its own `SessionEphemeral`
//! grant kind that nothing ever wrote.
//!
//! Two ledgers for one question is what made
//! `handlers_slash::security_ops::compute_user_assets_trust` necessary: it walked
//! the user's MCP config, asked the second ledger per server, and *derived* a
//! `WorkspaceTrustState` by counting rows into four buckets. A state machine
//! reading another state machine's output is not a design, it is the seam where
//! the two disagree.
//!
//! Now the user plane is the one ledger, keyed `workspace_key = 'user'`. The
//! asset's `AssetSpec` fingerprint is the `digest`, exactly as a project asset's
//! content digest is — same column, same comparison, same three outcomes
//! (`Trusted` / `Changed` / `Expired`), one projection.
//!
//! ## What it deliberately does not do
//!
//! It does not decide. `decisions()` returns the raw stored rows; the
//! *projection* into presentation states lives in one place
//! (`crate::security::workspace::project_user_asset`), so there is no second
//! answer to "is this trusted?" that can drift from the first.

use nuo_persistence::db::PersistenceHandle;
use nuo_trust::{StoredTrustGrant, TrustEffect};
/// Specification of an external capability unit subject to attestation.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]

pub enum AssetSpec {
    /// Physical OS child process (e.g. Stdio MCP server, lifecycle hooks).
    Process {
        command: Vec<String>,

        env: std::collections::BTreeMap<String, String>,
    },
    /// Remote network service endpoint (e.g. Streamable HTTP/SSE MCP server).
    RemoteEndpoint {
        url: String,

        headers: std::collections::BTreeMap<String, String>,
    },
}

impl AssetSpec {
    /// Compute the canonical SHA-256 cryptographic fingerprint of this specification.
    pub fn fingerprint(&self) -> String {
        use sha2::{Digest, Sha256};
        let mut hasher = Sha256::new();
        match self {
            Self::Process { command, env } => {
                hasher.update(b"process\0");
                for arg in command {
                    hasher.update(arg.as_bytes());
                    hasher.update(b"\0");
                }
                for (k, v) in env {
                    hasher.update(k.as_bytes());
                    hasher.update(b"=");
                    hasher.update(v.as_bytes());
                    hasher.update(b"\0");
                }
            }
            Self::RemoteEndpoint { url, headers } => {
                hasher.update(b"endpoint\0");
                hasher.update(url.as_bytes());
                hasher.update(b"\0");
                for (k, v) in headers {
                    hasher.update(k.as_bytes());
                    hasher.update(b":");
                    hasher.update(v.as_bytes());
                    hasher.update(b"\0");
                }
            }
        }
        format!("{:x}", hasher.finalize())
    }

    /// The settings panel and connector must attest exactly the same input.
    pub fn mcp(config: &nuo_persistence::config::McpServerConfig) -> Self {
        let environment = config.environment.clone().into_iter().collect();
        match &config.url {
            Some(url) => Self::RemoteEndpoint {
                url: url.clone(),
                headers: environment,
            },
            None => Self::Process {
                command: config.command.clone(),
                env: environment,
            },
        }
    }
}

/// Which kind of user-authored external asset a decision is about.
///
/// One axis per asset family, and the axis is **data** rather than a variant of
/// a locator enum, so the durable key stays `<axis>:<name>` and the table does
/// not need a column per kind. `UserMcp`/`UserSkill`/`UserHook` used to be three
/// `AssetLocator` variants for exactly this distinction; the distinction is real
/// and the three-variant encoding was not.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]

pub enum UserAssetAxis {
    /// A user-level Model Context Protocol server declared in the global config.
    Mcp,
    /// A user-level custom skill.
    Skill,
    /// A user-level lifecycle hook.
    Hook,
}

impl UserAssetAxis {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Mcp => "mcp",
            Self::Skill => "skill",
            Self::Hook => "hook",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Mcp => "User MCP server",
            Self::Skill => "User skill",
            Self::Hook => "User hook",
        }
    }
}

/// One user-authored external asset awaiting (or holding) a decision.
///
/// The pair is the durable identity; the `AssetSpec` fingerprint is the content
/// the decision was made against, so a changed command line or endpoint turns a
/// grant into `Changed` exactly as a changed file turns a project grant into
/// `Changed`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct UserAsset {
    pub axis: UserAssetAxis,
    pub name: String,
}

impl UserAsset {
    pub fn new(axis: UserAssetAxis, name: impl Into<String>) -> Self {
        Self {
            axis,
            name: name.into(),
        }
    }

    /// The `domain` column this asset occupies in the one ledger.
    pub fn domain(&self) -> String {
        format!("{}:{}", self.axis.as_str(), self.name)
    }

    pub fn label(&self) -> String {
        format!("{}: {}", self.axis.label(), self.name)
    }
}

/// The ledger scope key for the user plane.
///
/// One constant, so a `'user'` string literal cannot grow a sibling spelling and
/// silently create a second namespace inside the one table.
pub const USER_SCOPE_KEY: &str = "user";

/// Durable store for user-plane asset decisions.
#[derive(Debug, Clone)]
pub struct UserAssetLedger {
    handle: PersistenceHandle,
}

impl UserAssetLedger {
    pub fn for_handle(handle: PersistenceHandle) -> Self {
        Self { handle }
    }

    /// Read every user-plane decision. One `SELECT`, never a write
    /// (`[INV-SEC-21]`).
    pub fn decisions(&self) -> Result<Vec<StoredTrustGrant>, String> {
        self.handle
            .load_workspace_trust_grants_blocking(USER_SCOPE_KEY)
            .map_err(|error| format!("cannot read user asset decisions: {error}"))
    }

    /// Record one decision, in one statement.
    ///
    /// A grant carries the 30-day re-attestation lease; a refusal carries none,
    /// because a refusal stands until the asset's `AssetSpec` changes. That is
    /// the same rule the project plane follows, read from the same constant.
    pub fn decide(
        &self,
        asset: &UserAsset,
        spec: &AssetSpec,
        effect: TrustEffect,
    ) -> Result<(), String> {
        let expires_at_s = effect.expires_at(now_s());
        self.handle
            .upsert_workspace_trust_grant_blocking(
                USER_SCOPE_KEY.to_string(),
                asset.domain(),
                effect,
                spec.fingerprint(),
                expires_at_s,
            )
            .map_err(|error| format!("cannot record user asset decision: {error}"))
    }
}

fn now_s() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn ledger() -> UserAssetLedger {
        let dir = tempfile::tempdir().expect("tempdir");
        // The handle outlives the tempdir only for the test's duration.
        let handle = PersistenceHandle::spawn(dir.path().join("assets.db"), None);
        std::mem::forget(dir);
        UserAssetLedger::for_handle(handle)
    }

    fn server(name: &str) -> UserAsset {
        UserAsset {
            axis: UserAssetAxis::Mcp,
            name: name.to_string(),
        }
    }

    fn spec(command: Vec<&str>) -> AssetSpec {
        AssetSpec::Process {
            command: command.into_iter().map(str::to_string).collect(),
            env: BTreeMap::new(),
        }
    }

    /// Zero implicit trust: an undecided asset has no row at all, so every
    /// consumer projects it as `Quarantined`.
    #[test]
    fn an_undecided_asset_has_no_row() {
        let ledger = ledger();
        assert!(ledger.decisions().expect("read").is_empty());
    }

    #[test]
    fn a_grant_and_its_fingerprint_round_trip_through_the_one_table() {
        let ledger = ledger();
        let asset = server("sqlite_audit");
        let spec = spec(vec!["uvx", "mcp-server-sqlite"]);

        ledger
            .decide(&asset, &spec, TrustEffect::Granted)
            .expect("grant");

        let rows = ledger.decisions().expect("read");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].domain, "mcp:sqlite_audit");
        assert_eq!(rows[0].effect, TrustEffect::Granted);
        assert_eq!(rows[0].digest, spec.fingerprint());
        assert!(
            rows[0].expires_at_s > 0,
            "a grant must carry the re-attestation lease"
        );
    }

    #[test]
    fn a_refusal_carries_no_lease_because_it_stands_until_the_spec_moves() {
        let ledger = ledger();
        let asset = server("hands");
        let spec = spec(vec!["deno", "run"]);

        ledger
            .decide(&asset, &spec, TrustEffect::Denied)
            .expect("deny");

        let rows = ledger.decisions().expect("read");
        assert_eq!(rows[0].effect, TrustEffect::Denied);
        assert_eq!(
            rows[0].expires_at_s, 0,
            "a refusal has no expiry; only new content re-opens it"
        );
    }

    #[test]
    fn two_axes_with_the_same_name_are_distinct_rows() {
        let ledger = ledger();
        let spec = spec(vec!["tool"]);
        ledger
            .decide(
                &UserAsset {
                    axis: UserAssetAxis::Mcp,
                    name: "shared".into(),
                },
                &spec,
                TrustEffect::Granted,
            )
            .expect("mcp");
        ledger
            .decide(
                &UserAsset {
                    axis: UserAssetAxis::Skill,
                    name: "shared".into(),
                },
                &spec,
                TrustEffect::Denied,
            )
            .expect("skill");

        let rows = ledger.decisions().expect("read");
        assert_eq!(rows.len(), 2, "the axis is part of the identity");
        assert!(rows.iter().any(|r| r.domain == "mcp:shared"));
        assert!(rows.iter().any(|r| r.domain == "skill:shared"));
    }

    /// `[INV-SEC-31]`: repeated decisions on one asset replace each other, and
    /// a decision on a *different* asset is never collateral damage.
    #[test]
    fn re_deciding_one_asset_leaves_its_siblings_alone() {
        let ledger = ledger();
        let a = server("a");
        let b = server("b");
        ledger
            .decide(&a, &spec(vec!["a"]), TrustEffect::Granted)
            .expect("grant a");
        ledger
            .decide(&b, &spec(vec!["b"]), TrustEffect::Granted)
            .expect("grant b");
        ledger
            .decide(&a, &spec(vec!["a", "--v2"]), TrustEffect::Denied)
            .expect("re-decide a");

        let rows = ledger.decisions().expect("read");
        assert_eq!(rows.len(), 2);
        let a = rows.iter().find(|r| r.domain == "mcp:a").expect("a");
        let b = rows.iter().find(|r| r.domain == "mcp:b").expect("b");
        assert_eq!(a.effect, TrustEffect::Denied);
        assert_eq!(b.effect, TrustEffect::Granted);
    }
}
