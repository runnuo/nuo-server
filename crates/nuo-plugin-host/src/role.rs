//! Role Plugin host helpers shared by runtime and embedded hosts.
//!
//! Roles are declarative data, never code. Applying a role to an
//! `nuo-agent::Agent` stays in the runtime composition root, which owns that
//! engine dependency; admission posture helpers live here.

use crate::roles::{AgentDefinitionRegistry, check_role_plugin_admission};
use nuo_persistence::db::PersistenceHandle;
use nuo_trust::Admission;

/// Resolve the effective default confinement posture for `role_id`.
///
/// Built-in roles use [`nuo_protocol::AgentSelection::default_confined`].
/// Installed Role Plugins honor `permissions.confined` only when admitted;
/// an unadmitted plugin that requests `confined = false` fails closed to `true`.
#[must_use]
pub fn effective_default_confined(role_id: &str, persistence: &PersistenceHandle) -> bool {
    if let Some(plugin) = AgentDefinitionRegistry::load_one(role_id) {
        if plugin.manifest.permissions.confined {
            return true;
        }
        let admission = check_role_plugin_admission(persistence, &plugin, now_unix_s());
        return effective_plugin_confined(&plugin, admission);
    }
    nuo_protocol::AgentSelection::parse(role_id)
        .map(nuo_protocol::AgentSelection::default_confined)
        .unwrap_or(true)
}

/// Effective confinement once Admission has already been evaluated.
#[must_use]
pub fn effective_plugin_confined(
    plugin: &nuo_protocol::ResolvedAgentDefinition,
    admission: Admission,
) -> bool {
    if plugin.manifest.permissions.confined {
        true
    } else {
        !admission.is_admitted()
    }
}

fn now_unix_s() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}
