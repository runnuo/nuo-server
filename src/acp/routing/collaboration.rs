//! Directed links compose into chains, trees, hubs, and arbitrary graphs.
//! Groups are cliques with their own board. Overlapping groups do not merge.
use super::policy::{ChannelAccess, ChannelAction, MemberRef, RoutingDecision, RoutingPolicy};
use crate::acp::{AgentAddress, AgentEnvelope, ChannelId, MessageIntent, ProtocolError, Result};
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, HashSet};
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LinkAction {
    Delegate,
    Query,
    Steer,
}

#[derive(Debug, Default)]
pub struct CollaborationPolicy {
    links: HashSet<(AgentAddress, AgentAddress, LinkAction)>,
    groups: Vec<BTreeSet<AgentAddress>>,
}

impl CollaborationPolicy {
    /// Hosted configuration grants task delegation only. The sender of a
    /// correlated reply needs no reciprocal right to start a new delegation.
    pub fn from_sessions(groups: &[Vec<String>], links: &[[String; 2]]) -> Result<Self> {
        let mut policy = Self::default();
        for group in groups {
            let members: Vec<_> = group
                .iter()
                .map(|id| AgentAddress::session(id))
                .collect::<Result<_>>()?;
            policy.add_group(members)?;
        }
        for [from, to] in links {
            policy.grant(
                AgentAddress::session(from)?,
                AgentAddress::session(to)?,
                LinkAction::Delegate,
            )?;
        }
        Ok(policy)
    }

    pub fn grant(
        &mut self,
        from: AgentAddress,
        to: AgentAddress,
        action: LinkAction,
    ) -> Result<()> {
        if from == to {
            return Err(ProtocolError::RoomError(
                "self links are not allowed".into(),
            ));
        }
        self.links.insert((from, to, action));
        Ok(())
    }

    pub fn add_group(&mut self, agents: Vec<AgentAddress>) -> Result<()> {
        let len = agents.len();
        let group = agents.into_iter().collect::<BTreeSet<_>>();
        if len < 2 || len != group.len() {
            return Err(ProtocolError::RoomError(
                "a group needs at least two distinct members and no duplicates".into(),
            ));
        }
        if !self.groups.contains(&group) {
            self.groups.push(group);
        }
        Ok(())
    }

    /// Structural grants for tool advertisement. Live dispatch still checks
    /// endpoints and their canonical workspace bindings for every request.
    pub fn is_group_member(&self, address: &AgentAddress) -> bool {
        self.groups.iter().any(|group| group.contains(address))
    }

    pub fn can_initiate(&self, address: &AgentAddress, action: LinkAction) -> bool {
        (action == LinkAction::Delegate && self.is_group_member(address))
            || self
                .links
                .iter()
                .any(|(from, _, grant)| from == address && *grant == action)
    }

    /// The configured incoming edges. The host uses these to open and
    /// revoke receive grants. Live membership and workspace checks still
    /// apply independently at dispatch time.
    pub fn sources_for(
        &self,
        address: &AgentAddress,
        action: LinkAction,
    ) -> BTreeSet<AgentAddress> {
        let mut sources = self
            .links
            .iter()
            .filter(|(_, to, grant)| to == address && *grant == action)
            .map(|(from, _, _)| from.clone())
            .collect::<BTreeSet<_>>();
        if action == LinkAction::Delegate {
            for group in self.groups.iter().filter(|group| group.contains(address)) {
                sources.extend(group.iter().filter(|peer| *peer != address).cloned());
            }
        }
        sources
    }

    fn permits(&self, from: MemberRef<'_>, to: MemberRef<'_>, action: LinkAction) -> bool {
        from.address != to.address
            && from.workspace.is_some()
            && from.workspace == to.workspace
            && (self
                .links
                .contains(&(from.address.clone(), to.address.clone(), action))
                || (action == LinkAction::Delegate
                    && self
                        .groups
                        .iter()
                        .any(|g| g.contains(from.address) && g.contains(to.address))))
    }
}

/// Separate retained logs even if membership changes, groups are reordered,
/// or the same session identifiers later attach to a different workspace.
fn board_id(group: &BTreeSet<AgentAddress>, workspace: &Path) -> Result<ChannelId> {
    let mut hash = Sha256::new();
    for field in std::iter::once(workspace.as_os_str().as_encoded_bytes())
        .chain(group.iter().map(|address| address.as_str().as_bytes()))
    {
        hash.update((field.len() as u64).to_be_bytes());
        hash.update(field);
    }
    let digest = format!("{:x}", hash.finalize());
    ChannelId::new(format!("group/{}", &digest[..32]))
}

impl RoutingPolicy for CollaborationPolicy {
    fn discover(&self, from: MemberRef<'_>, to: MemberRef<'_>) -> bool {
        self.permits(from, to, LinkAction::Delegate)
    }

    fn channels(&self, member: MemberRef<'_>, _: ChannelAction) -> ChannelAccess {
        let roots = member
            .workspace
            .into_iter()
            .flat_map(|workspace| {
                self.groups
                    .iter()
                    .filter(|g| g.contains(member.address))
                    .filter_map(move |group| board_id(group, workspace).ok())
            })
            .collect();
        ChannelAccess::Roots(roots)
    }

    fn evaluate(
        &self,
        env: &AgentEnvelope,
        from: MemberRef<'_>,
        to: MemberRef<'_>,
    ) -> RoutingDecision {
        let allowed = match &env.intent {
            MessageIntent::Delegate(_) => self.permits(from, to, LinkAction::Delegate),
            MessageIntent::Query(_) => self.permits(from, to, LinkAction::Query),
            MessageIntent::Resolve(_) | MessageIntent::Reject(_) | MessageIntent::Inform(_)
                if env.settles_request() =>
            {
                self.permits(to, from, LinkAction::Delegate)
                    || self.permits(to, from, LinkAction::Query)
            }
            MessageIntent::Steer(_) => {
                (matches!(
                    from.address.as_str(),
                    "agent://local/hypervisor" | "agent://local/hypervisor/archivist"
                ) && to.address.authority() == "local"
                    && to.address.path().starts_with("session/"))
                    || self.permits(from, to, LinkAction::Steer)
            }
            MessageIntent::ChannelNotify(payload) => {
                &payload.from == from.address
                    && self
                        .channels(from, ChannelAction::Publish)
                        .allows(&payload.channel)
                    && self
                        .channels(to, ChannelAction::Subscribe)
                        .allows(&payload.channel)
            }
            _ => false,
        };
        if allowed {
            RoutingDecision::Allow
        } else {
            RoutingDecision::Deny {
                reason: "no authorized collaboration link".into(),
            }
        }
    }
}
