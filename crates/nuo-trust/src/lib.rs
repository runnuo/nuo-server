//! Server policy for approvals bound to the exact content a human reviewed.
//! The caller supplies time, the current digest and a decision from the correct scope.

/// Default lease for a granted decision: 30 calendar days.
///
/// One constant, so a project domain and a user asset cannot drift into two
/// re-attestation rhythms — which is what happened when the asset ledger kept
/// its own `ATTESTATION_LEASE_TTL_SECS` beside this one.
const GRANT_LEASE_TTL_SECS: u64 = 30 * 86_400;

/// The durable effect of one decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrustEffect {
    /// A human approved this content, identified by its digest.
    Granted,
    /// A human refused this content. Not re-asked until the digest moves.
    Denied,
}

impl TrustEffect {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Granted => "granted",
            Self::Denied => "denied",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "granted" => Some(Self::Granted),
            "denied" => Some(Self::Denied),
            _ => None,
        }
    }
}

/// One stored decision, as read back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredTrustGrant {
    pub domain: String,
    pub effect: TrustEffect,
    /// Content fingerprint the decision was made against.
    pub digest: String,
    /// `0` means no lease.
    pub expires_at_s: u64,
    pub decided_at_s: u64,
}

impl TrustEffect {
    pub fn expires_at(self, now_s: u64) -> u64 {
        match self {
            Self::Granted => now_s.saturating_add(GRANT_LEASE_TTL_SECS),
            Self::Denied => 0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Admission {
    NotRequired,
    Pending,
    Changed,
    Denied,
    Expired,
    Trusted,
}

impl Admission {
    /// Callers establish whether an approval is required before evaluating it.
    #[must_use]
    pub fn evaluate(stored: Option<&StoredTrustGrant>, digest: &str, now_s: u64) -> Self {
        match stored {
            None => Self::Pending,
            Some(g) if g.digest != digest => Self::Changed,
            Some(g) if g.effect == TrustEffect::Denied => Self::Denied,
            Some(g) if g.expires_at_s != 0 && now_s >= g.expires_at_s => Self::Expired,
            Some(_) => Self::Trusted,
        }
    }

    #[must_use]
    pub fn is_admitted(self) -> bool {
        matches!(self, Self::NotRequired | Self::Trusted)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::NotRequired => "not_required",
            Self::Trusted => "trusted",
            Self::Pending => "pending",
            Self::Changed => "changed",
            Self::Denied => "denied",
            Self::Expired => "expired",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn grants_are_exclusive_at_expiry_and_denials_follow_the_digest() {
        let mut row = StoredTrustGrant {
            domain: "skills".into(),
            effect: TrustEffect::Granted,
            digest: "a".into(),
            expires_at_s: 100,
            decided_at_s: 1,
        };
        assert_eq!(Admission::evaluate(None, "a", 99), Admission::Pending);
        assert_eq!(Admission::evaluate(Some(&row), "a", 99), Admission::Trusted);
        assert_eq!(
            Admission::evaluate(Some(&row), "a", 100),
            Admission::Expired
        );
        assert_eq!(
            Admission::evaluate(Some(&row), "a", 101),
            Admission::Expired
        );
        row.effect = TrustEffect::Denied;
        assert_eq!(row.effect.expires_at(12), 0);
        assert_eq!(Admission::evaluate(Some(&row), "a", 101), Admission::Denied);
        assert_eq!(
            Admission::evaluate(Some(&row), "b", 101),
            Admission::Changed
        );
        row.effect = TrustEffect::Granted;
        row.expires_at_s = 0;
        assert_eq!(
            Admission::evaluate(Some(&row), "a", 101),
            Admission::Trusted
        );
    }
}
