//! Thread registry: owns live sessions, coordinates hosting and lifecycle.

pub(super) use crate::composition::bootstrap::BootstrapParams;
pub(super) use nuo_agent::Agent;
pub(super) use nuo_persistence::thread::ThreadSession;
pub(super) use nuo_protocol::{AgentDefinition, AgentIdentity};
pub(super) use nuo_protocol::{
    AgentRequest, AgentResponse, MonitorAction, MonitorEvent, MonitorSnapshot, MonitoredThread,
    PermissionDecision, ThreadActivity, ThreadFilter, ThreadHosting, ThreadOverview,
    ThreadRemovalReport, ThreadRemovalSkip, ThreadTarget,
};
pub(super) use nuo_sessions::monitor::MonitorTracker;
pub(super) use nuo_sessions::{AttachSyncBuffer, is_attach_sync_event};
pub(super) use std::collections::HashMap;
pub(super) use std::path::PathBuf;
pub(super) use std::sync::Arc;
pub(super) use tokio::sync::{Mutex, broadcast, mpsc};
pub(super) use tokio_util::sync::CancellationToken;

pub mod lifecycle;
pub(crate) mod memory;
pub mod monitor;
mod peer;
pub mod resolution;
mod schedule_notice;
mod scheduled;
pub mod types;

#[cfg(test)]
mod tests;

pub(crate) use schedule_notice::is_schedule_notice;
pub use types::*;
