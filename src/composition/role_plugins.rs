//! Role Plugin runtime bridge at the composition root.
//!
//! `nuo-agent` stays decoupled from plugin loading; this module is the single
//! composition seam that applies a role (built-in or installed data package) to
//! an `Agent`, evaluates Admission for an unconfined posture, and computes the
//! effective default confinement.

use std::path::PathBuf;

use nuo_agent::{Agent, SwitchedRole};
use nuo_persistence::db::PersistenceHandle;
use nuo_plugin_host::role::effective_plugin_confined;
use nuo_plugin_host::roles::{RolePluginRegistry, check_role_plugin_admission};

/// Unified outcome of activating a role (built-in or plugin) on a live [`Agent`].
#[derive(Debug, Clone)]
pub struct RoleActivation {
    pub switched: SwitchedRole,
    pub manifest: nuo_protocol::ThreadRoleManifest,
    pub default_confined: bool,
}

/// Activate a role (plugin or built-in) on `agent` in one atomic composition call.
pub fn activate_role(
    agent: &Agent,
    role_id: &str,
    persistence: &PersistenceHandle,
    workspace_root: Option<PathBuf>,
) -> Option<RoleActivation> {
    let trimmed = role_id.trim();
    if let Some(plugin) = RolePluginRegistry::load_one(trimmed) {
        let switched = agent.apply_resolved_plugin(&plugin);
        agent.set_permission_scope(switched.id.as_str(), workspace_root);
        let admission = check_role_plugin_admission(persistence, &plugin, now_unix_s());
        let default_confined = effective_plugin_confined(&plugin, admission);
        return Some(RoleActivation {
            manifest: nuo_plugin_host::roles::manifest_for_plugin(&plugin),
            switched,
            default_confined,
        });
    }

    let switched = agent.apply_role(trimmed)?;
    agent.set_permission_scope(switched.id.as_str(), workspace_root);
    let default_confined = nuo_protocol::MainAgentRole::parse(switched.id.as_str())
        .map(nuo_protocol::MainAgentRole::default_confined)
        .unwrap_or(true);
    Some(RoleActivation {
        manifest: nuo_protocol::ThreadRoleManifest::developer(),
        switched,
        default_confined,
    })
}

/// Resolve the effective default confinement posture for `role_id`.
pub fn effective_role_default_confined(role_id: &str, persistence: &PersistenceHandle) -> bool {
    nuo_plugin_host::role::effective_default_confined(role_id, persistence)
}

fn now_unix_s() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}
