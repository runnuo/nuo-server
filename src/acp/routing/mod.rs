pub mod collaboration;
pub use collaboration::{CollaborationPolicy, LinkAction};
pub mod fabric;
pub mod mailbox;
pub mod policy;
pub mod router;
pub mod tracker;

pub use fabric::{Fabric, FabricMember};
pub use mailbox::{Mailbox, MailboxCore, MailboxHandle};
pub use policy::{
    AllowAllPolicy, ChannelAccess, ChannelAction, FnRoutingPolicy, MemberRef, RoutingDecision,
    RoutingPolicy,
};
pub use router::{AgentRouter, BoundaryEnforcement};
pub use tracker::{AgentPresence, PresenceTracker};

#[cfg(test)]
mod tests;
