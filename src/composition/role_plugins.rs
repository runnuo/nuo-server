//! Role Plugin runtime bridge at the composition root.
//!
//! `nuo-agent` stays decoupled from plugin loading; this module is the single
//! composition seam that applies a role (built-in or installed data package) to
//! an `Agent`, evaluates Admission for an unconfined posture, and computes the
//! effective default confinement.

use std::{collections::BTreeMap, path::PathBuf, sync::Arc};

use nuo_agent::{Agent, SwitchedRole};
use nuo_persistence::db::PersistenceHandle;
use nuo_plugin_host::role::effective_plugin_confined;
use nuo_plugin_host::roles::{AgentDefinitionRegistry, check_role_plugin_admission};
use nuo_protocol::spawn::DelegatedToolGrant;

/// Unified outcome of activating a role (built-in or plugin) on a live [`Agent`].
#[derive(Debug, Clone)]
pub struct RoleActivation {
    pub switched: SwitchedRole,
    pub manifest: nuo_protocol::ThreadAgentSnapshot,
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
    if let Some(plugin) = AgentDefinitionRegistry::load_one(trimmed) {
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
    let default_confined = nuo_protocol::AgentSelection::parse(switched.id.as_str())
        .map(nuo_protocol::AgentSelection::default_confined)
        .unwrap_or(true);
    Some(RoleActivation {
        manifest: nuo_protocol::ThreadAgentSnapshot::developer(),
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

/// The parent's runtime and the package identities pinned for its children.
/// Model calls and host workflows both revalidate after acquiring a child slot.
#[derive(Clone)]
pub struct SessionSpawn {
    pub(crate) runtime: Arc<nuo_agent::SpawnRuntime>,
    plugin_digests: Arc<std::sync::RwLock<BTreeMap<String, String>>>,
    refresh: Arc<std::sync::Mutex<()>>,
    has_workspace: bool,
}

impl SessionSpawn {
    pub(crate) fn new(
        runtime: Arc<nuo_agent::SpawnRuntime>,
        plugin_digests: BTreeMap<String, String>,
        has_workspace: bool,
        persistence: &PersistenceHandle,
    ) -> Self {
        let plugin_digests = Arc::new(std::sync::RwLock::new(plugin_digests));
        // Capture the live pins, never the runtime that owns this callback.
        // The runtime separately checks the exact queued template after the
        // asynchronous lookup, including concurrent catalog replacements.
        let pins = plugin_digests.clone();
        let db = persistence.clone();
        runtime.bind_spawn_authorizer(move |role| {
            let expected = pinned_digest(&pins, role);
            Box::pin(verify_role(role.to_owned(), expected, db.clone()))
        });
        Self {
            runtime,
            plugin_digests,
            refresh: Arc::new(std::sync::Mutex::new(())),
            has_workspace,
        }
    }

    pub(crate) fn digests(&self) -> BTreeMap<String, String> {
        self.plugin_digests
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Incrementally synchronize this live session's spawn catalog with an
    /// updated `[collaboration].spawn` grant list.
    ///
    /// - Revoked grants are removed immediately.
    /// - Already-granted plugin roles keep their original pinned template and
    ///   digest so an unrelated config edit can never silently re-hash a
    ///   tampered role file on disk.
    /// - Newly granted roles are loaded, admission-checked, and exposed
    ///   without restarting the hosted parent session.
    pub(crate) fn sync_grants(
        &self,
        grants: Option<&[String]>,
        tools: &[DelegatedToolGrant],
        persistence: &PersistenceHandle,
    ) {
        // Concurrent refreshes must build from the same catalog/digest pair.
        // Do not block live admission reads while loading newly granted roles.
        let _refresh = self.refresh.lock().unwrap_or_else(|e| e.into_inner());
        let current_catalog = self.runtime.catalog();
        let current_digests = self.digests();
        let (mut next_catalog, next_digests) = sync_catalog(
            &current_catalog,
            &current_digests,
            grants,
            self.has_workspace,
            AgentDefinitionRegistry::load_one,
            |plugin| check_role_plugin_admission(persistence, plugin, now_unix_s()).is_admitted(),
        );
        next_catalog.apply_delegated_tools(tools);
        // Keep readers of the new pins behind the catalog swap.
        let mut pins = self
            .plugin_digests
            .write()
            .unwrap_or_else(|e| e.into_inner());
        *pins = next_digests;
        self.runtime.replace_catalog(next_catalog);
    }

    /// The filesystem and trust store can change while a thread stays hosted.
    /// Loading a replacement must never silently authorize an older template.
    pub(crate) async fn revalidate(
        &self,
        role: &str,
        persistence: &PersistenceHandle,
    ) -> Result<(), String> {
        if self.runtime.catalog().get(role).is_none() {
            return Err(format!("role '{role}' is unavailable in this session"));
        }
        let expected = pinned_digest(&self.plugin_digests, role);
        verify_role(role.to_owned(), expected, persistence.clone()).await
    }
}

fn pinned_digest(pins: &std::sync::RwLock<BTreeMap<String, String>>, role: &str) -> Option<String> {
    pins.read()
        .unwrap_or_else(|e| e.into_inner())
        .get(role)
        .cloned()
}

async fn verify_role(
    id: String,
    expected: Option<String>,
    persistence: PersistenceHandle,
) -> Result<(), String> {
    let Some(expected) = expected else {
        // The digest map and catalog can be mid-refresh. A missing custom
        // role pin must not turn a plugin into a built-in.
        return if nuo_protocol::SubAgentProfile::find(&id).is_some() {
            Ok(())
        } else {
            Err(format!(
                "role '{id}' has no installed package in this session"
            ))
        };
    };
    tokio::task::spawn_blocking(move || {
        if AgentDefinitionRegistry::load_one(&id).is_some_and(|plugin| {
            plugin.manifest.id == id
                && plugin.content_digest == expected
                && check_role_plugin_admission(&persistence, &plugin, now_unix_s()).is_admitted()
        }) {
            Ok(())
        } else {
            Err(format!("role '{id}' changed or lost admission"))
        }
    })
    .await
    .map_err(|error| format!("could not verify role: {error}"))?
}

/// Resolve exactly the host's grant list, without loading unrelated packages.
/// A missing or untrusted role cannot fall back to the default developer role.
pub(super) fn spawn_catalog(
    grants: Option<&[String]>,
    tools: &[DelegatedToolGrant],
    persistence: &PersistenceHandle,
    has_workspace: bool,
) -> (nuo_protocol::SpawnCatalog, BTreeMap<String, String>) {
    let (mut catalog, digests) = resolve_catalog(
        grants,
        has_workspace,
        AgentDefinitionRegistry::load_one,
        |plugin| check_role_plugin_admission(persistence, plugin, now_unix_s()).is_admitted(),
    );
    catalog.apply_delegated_tools(tools);
    (catalog, digests)
}

fn resolve_catalog(
    grants: Option<&[String]>,
    has_workspace: bool,
    load: impl Fn(&str) -> Option<nuo_protocol::ResolvedAgentDefinition>,
    admitted: impl Fn(&nuo_protocol::ResolvedAgentDefinition) -> bool,
) -> (nuo_protocol::SpawnCatalog, BTreeMap<String, String>) {
    sync_catalog(
        &nuo_protocol::SpawnCatalog::default(),
        &BTreeMap::new(),
        grants,
        has_workspace,
        load,
        admitted,
    )
}

fn sync_catalog(
    current: &nuo_protocol::SpawnCatalog,
    current_digests: &BTreeMap<String, String>,
    grants: Option<&[String]>,
    has_workspace: bool,
    load: impl Fn(&str) -> Option<nuo_protocol::ResolvedAgentDefinition>,
    admitted: impl Fn(&nuo_protocol::ResolvedAgentDefinition) -> bool,
) -> (nuo_protocol::SpawnCatalog, BTreeMap<String, String>) {
    use nuo_protocol::{AgentDefinition, SpawnCatalog, SpawnTemplate};
    let mut catalog = SpawnCatalog::builtins();
    let mut digests = BTreeMap::new();
    let Some(grants) = grants else {
        return (catalog, digests);
    };
    catalog.retain(|name| grants.iter().any(|id| id == name));
    for id in grants {
        if catalog.get(id).is_some() {
            continue;
        }
        // Carry forward already-pinned plugin roles verbatim without re-reading
        // disk so an unrelated grant edit never silently accepts a tampered file.
        if let Some(existing) = current.get(id)
            && let Some(digest) = current_digests.get(id)
        {
            if catalog.insert(existing).is_ok() {
                digests.insert(id.clone(), digest.clone());
            }
            continue;
        }
        let Some(plugin) = load(id) else {
            tracing::warn!(role = %id, "spawn role unavailable");
            continue;
        };
        if plugin.manifest.id != *id
            || (plugin.manifest.workspace_bound() && !has_workspace)
            || !admitted(&plugin)
        {
            tracing::warn!(role = %id, "spawn role not admitted in this session");
            continue;
        }
        let profile = AgentDefinition::from_plugin(&plugin);
        if let Err(error) = catalog.insert(SpawnTemplate::from_definition(profile)) {
            tracing::warn!(role = %id, %error, "invalid spawn template");
        } else {
            digests.insert(id.clone(), plugin.content_digest);
        }
    }
    (catalog, digests)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn only_builtin_roles_can_run_without_a_session_digest() {
        let db = crate::test_support::database();
        verify_role("explore".into(), None, db.clone())
            .await
            .unwrap();
        let err = verify_role("nx-reviewer".into(), None, db)
            .await
            .unwrap_err();
        assert!(err.contains("no installed package"), "{err}");
    }

    #[tokio::test]
    async fn scheduled_plugin_must_match_the_session_snapshot() {
        let _paths = crate::test_support::sandboxed_paths();
        let dir = nuo_host::paths::get().roles_dir().join("scout");
        std::fs::create_dir_all(&dir).unwrap();
        let prompt = dir.join("prompt.md");
        std::fs::write(&prompt, "Read and summarize").unwrap();
        std::fs::write(
            dir.join("role.toml"),
            r#"
schema_version = 5
id = "scout"
name = "Scout"
description = "Read reports"
prompt_file = "prompt.md"
[capabilities]
tools = ["read"]
[permissions]
confined = true
"#,
        )
        .unwrap();
        let db = crate::test_support::database();
        let (catalog, plugin_digests) = spawn_catalog(Some(&["scout".into()]), &[], &db, true);
        let spawn = SessionSpawn::new(
            Arc::new(nuo_agent::SpawnRuntime::new(
                Arc::new(nuo_protocol::unavailable::NoProvider),
                nuo_tool_sdk::ToolSet::default(),
                catalog,
            )),
            plugin_digests,
            true,
            &db,
        );
        spawn.revalidate("scout", &db).await.unwrap();
        // A cached, confined template still observes the owner's live denial.
        let role = AgentDefinitionRegistry::load_one("scout").unwrap();
        nuo_plugin_host::roles::deny_role_plugin(&db, &role).unwrap();
        assert!(spawn.revalidate("scout", &db).await.is_err());
        nuo_plugin_host::roles::approve_role_plugin(&db, &role, now_unix_s()).unwrap();
        spawn.revalidate("scout", &db).await.unwrap();
        std::fs::write(&prompt, "Replacement").unwrap();
        assert!(spawn.revalidate("scout", &db).await.is_err());
        // Adding an unrelated grant must not silently re-hash the tampered role.
        spawn.sync_grants(Some(&["scout".into(), "explore".into()]), &[], &db);
        assert!(spawn.runtime.catalog().get("explore").is_some());
        assert!(spawn.revalidate("scout", &db).await.is_err());
        // Revoking removes the role immediately.
        spawn.sync_grants(Some(&["explore".into()]), &[], &db);
        assert!(spawn.runtime.catalog().get("scout").is_none());
        assert!(spawn.digests().is_empty());
        std::fs::remove_file(&prompt).unwrap();
        assert!(spawn.revalidate("scout", &db).await.is_err());
    }

    #[test]
    fn spawn_grants_are_exact_and_never_fall_back_to_developer() {
        let load = |id: &str| {
            if id == "missing" {
                return None;
            }
            Some(nuo_protocol::ResolvedAgentDefinition {
                manifest: nuo_protocol::AgentDefinitionManifest {
                    id: id.into(),
                    name: "Research".into(),
                    ..Default::default()
                },
                resolved_instructions: Some("Trace sources".into()),
                root_dir: Default::default(),
                content_digest: "test".into(),
            })
        };
        let configured = ["explore", "scout", "missing", "title", "blocked"].map(String::from);
        let (catalog, digests) = resolve_catalog(Some(&configured), true, load, |p| {
            p.manifest.id != "blocked"
        });
        assert_eq!(
            digests,
            BTreeMap::from([("scout".to_owned(), "test".to_owned())])
        );
        assert_eq!(catalog.names().collect::<Vec<_>>(), ["explore", "scout"]);
        assert!(
            catalog
                .get("scout")
                .unwrap()
                .definition
                .identity
                .preamble()
                .contains("Trace sources")
        );
        assert!(
            resolve_catalog(Some(&[]), true, load, |_| true)
                .0
                .is_empty()
        );
        assert!(
            resolve_catalog(Some(&["scout".into()]), false, load, |_| true)
                .0
                .is_empty()
        );
        assert_eq!(
            resolve_catalog(None, false, load, |_| true)
                .0
                .names()
                .count(),
            3
        );
    }
}
