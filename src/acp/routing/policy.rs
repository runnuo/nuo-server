//! Host-defined rights on live agent addresses. A link conveys no ownership,
//! spawn permission, cancellation right, or access to the other agent's files.

use crate::acp::{AgentAddress, AgentEnvelope, ChannelId};
use std::{fmt::Debug, path::Path};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RoutingDecision {
    Allow,
    Deny { reason: String },
}

/// A trusted local binding supplied by the router, never by the envelope.
#[derive(Clone, Copy, Debug)]
pub struct MemberRef<'a> {
    pub address: &'a AgentAddress,
    pub workspace: Option<&'a Path>,
}

#[derive(Clone, Copy, Debug)]
pub enum ChannelAction {
    Read,
    Publish,
    Subscribe,
    Coordinate,
    Open,
}

/// Limits apply to whole path segments, so `a/b` cannot address `a/bc`.
#[derive(Debug, Clone)]
pub enum ChannelAccess {
    All,
    Roots(Vec<ChannelId>),
}

impl ChannelAccess {
    pub fn allows(&self, id: &ChannelId) -> bool {
        match self {
            Self::All => true,
            Self::Roots(roots) => roots.iter().any(|root| id == root || id.is_within(root)),
        }
    }
}

/// Host policy controls both discovery and actual delivery. New policies must
/// explicitly expose peers and boards. Suppressing discovery alone never
/// protects a guessed address.
pub trait RoutingPolicy: Send + Sync + Debug {
    fn evaluate(
        &self,
        envelope: &AgentEnvelope,
        from: MemberRef<'_>,
        to: MemberRef<'_>,
    ) -> RoutingDecision;

    fn discover(&self, _from: MemberRef<'_>, _to: MemberRef<'_>) -> bool {
        false
    }

    fn channels(&self, _member: MemberRef<'_>, _action: ChannelAction) -> ChannelAccess {
        ChannelAccess::Roots(Vec::new())
    }
}

/// Explicit opt-in for a trusted, single-room fabric.
#[derive(Debug, Default, Clone, Copy)]
pub struct AllowAllPolicy;

impl RoutingPolicy for AllowAllPolicy {
    fn evaluate(&self, _: &AgentEnvelope, _: MemberRef<'_>, _: MemberRef<'_>) -> RoutingDecision {
        RoutingDecision::Allow
    }

    fn discover(&self, _: MemberRef<'_>, _: MemberRef<'_>) -> bool {
        true
    }

    fn channels(&self, _: MemberRef<'_>, _: ChannelAction) -> ChannelAccess {
        ChannelAccess::All
    }
}

pub struct FnRoutingPolicy<F> {
    evaluator: F,
}

impl<F> FnRoutingPolicy<F> {
    pub fn new(evaluator: F) -> Self {
        Self { evaluator }
    }
}

impl<F> Debug for FnRoutingPolicy<F> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FnRoutingPolicy").finish()
    }
}

impl<F> RoutingPolicy for FnRoutingPolicy<F>
where
    F: Fn(&AgentEnvelope) -> RoutingDecision + Send + Sync,
{
    fn evaluate(
        &self,
        envelope: &AgentEnvelope,
        _: MemberRef<'_>,
        _: MemberRef<'_>,
    ) -> RoutingDecision {
        (self.evaluator)(envelope)
    }
}
