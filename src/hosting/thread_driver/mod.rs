//! The driver for one live agent session.
//!
//! [`ThreadDriver`] owns the request receiver and every long-lived dependency
//! needed to serve that session: the `Agent`, session store, configuration,
//! provider telemetry, cancellation state, and frontend
//! bridge. [`ThreadDriver::run`] consumes the driver, dispatches each
//! [`AgentRequest`] to its handler, and exits when all request senders are
//! dropped.
//!
//! The implementation still destructures the driver into the local names used
//! by the original inline task. This keeps the dispatch body unchanged while
//! making its ownership boundary explicit.
use crate::handlers::handlers_chat::ChatEnv;
use crate::handlers::handlers_slash::SlashEnv;
use crate::integrations::mcp::McpRuntime;
use nuo_agent::orchestration::round_response;
use nuo_agent::{Agent, RoundLifecycle, SubagentRegistry};
use nuo_persistence::thread::ThreadSession;
use nuo_protocol::{AgentRequest, AgentResponse, LoopStatus, Provider};
use nuo_skills::SkillRegistry;

pub async fn send_harness_state_for_session(
    tx: &mpsc::UnboundedSender<AgentResponse>,
    session_id: &str,
    agent: &Agent,
    session: &ThreadSession,
    loop_status: LoopStatus,
) {
    let round_counter = agent
        .round_count()
        .saturating_add(u64::from(!loop_status.is_idle()));
    let retry_pending = loop_status.is_idle() && session.retry_pending().await.is_some();
    let _ = tx.send(round_response(
        session_id,
        nuo_protocol::RoundEvent::HarnessState(nuo_protocol::HarnessSnapshot {
            loop_status,
            round_counter,
            unattended: agent.unattended(),
            confined: agent.is_confined(),
            workspace_security: agent.workspace_security(),
            retry_pending,
            role: agent.active_role().or_else(|| session.role()),
            agent_name: agent.active_agent_name().or_else(|| session.agent_name()),
            room: agent.room_config().or_else(|| session.room_config()),
            workspace: session
                .workspace()
                .map(|w| w.root.to_string_lossy().to_string())
                .or_else(|| {
                    agent
                        .workspace_root()
                        .map(|p| p.to_string_lossy().to_string())
                }),
        }),
    ));
}

use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use tokio::sync::mpsc;

use crate::composition::startup::ThreadStart;
use crate::hosting::thread_view::{build_sessions_overview, provider_key_status};

mod driver;
mod followup;
mod recovery;
mod titler;

pub(crate) use self::driver::SessionContext;
pub use self::driver::ThreadDriver;
pub(crate) use self::followup::FollowUpQueue;
pub(crate) use self::titler::SessionTitler;

use crate::security::workspace::WorkspaceSecurityStore;
