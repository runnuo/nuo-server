//! agent definition discovery, deterministic content digesting, and Admission
//! evaluation.
//!
//! Roles are self-contained declarative package directories under
//! `$XDG_CONFIG_HOME/nuo-server/roles/<role-id>/`:
//!
//! ```text
//! roles/<role-id>/
//!   agent.toml         # Required AgentDefinitionManifest (schema v5, closed)
//!   prompt.md          # Optional prompt_file
//! ```
//!
//! The legacy flat `roles.toml` file is retired (`[INV-ROLEPLUG-01]`).
//! Admission grants reuse `workspace_trust_grants` under the dedicated scope
//! [`ROLE_PLUGIN_TRUST_SCOPE`] (`[INV-ROLEPLUG-04]`, `[INV-SEC-31]`).

use nuo_trust::Admission;
use std::collections::BTreeMap;
use std::path::Path;

use nuo_protocol::{
    AgentDefinitionManifest, AgentSelection, ResolvedAgentDefinition, ThreadAgentSnapshot,
    is_valid_agent_definition_id,
};
use sha2::{Digest, Sha256};

use nuo_persistence::db::PersistenceHandle;
use nuo_trust::{StoredTrustGrant, TrustEffect};

/// Dedicated `workspace_trust_grants.workspace_key` for agent definition Admission.
pub const ROLE_PLUGIN_TRUST_SCOPE: &str = "__role_plugins__";

const MAX_ROLE_MANIFEST_BYTES: u64 = 256 * 1024;
const MAX_ROLE_PROMPT_BYTES: u64 = 512 * 1024;

/// Storage stays under roles/ so existing admissions and sessions resolve
/// the same definition. Never pick one of two competing manifests.
pub(crate) fn manifest_name(dir: &Path) -> Result<&'static str, String> {
    let present = |file: &str| match dir.join(file).symlink_metadata() {
        Ok(meta) if meta.is_file() => Ok(true),
        Ok(_) => Err(format!("expected regular {file}")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.to_string()),
    };
    match (present("agent.toml")?, present("role.toml")?) {
        (true, false) => Ok("agent.toml"),
        (false, true) => Ok("role.toml"),
        (true, true) => Err("ambiguous agent manifests".into()),
        _ => Err("missing agent.toml".into()),
    }
}

pub(crate) fn has_manifest(dir: &Path) -> bool {
    ["agent.toml", "role.toml"]
        .iter()
        .any(|name| dir.join(name).is_file())
}

fn read_bounded_file(path: &Path, max_bytes: u64, label: &str) -> Result<Vec<u8>, String> {
    let meta = std::fs::metadata(path)
        .map_err(|error| format!("failed to stat {label} ({}): {error}", path.display()))?;
    if !meta.is_file() {
        return Err(format!(
            "{label} ({}) is not a regular file",
            path.display()
        ));
    }
    if meta.len() > max_bytes {
        return Err(format!(
            "{label} ({}) is {} bytes, exceeding limit of {max_bytes} bytes",
            path.display(),
            meta.len()
        ));
    }
    std::fs::read(path)
        .map_err(|error| format!("failed to read {label} ({}): {error}", path.display()))
}

/// Trust domain key for one agent definition inside [`ROLE_PLUGIN_TRUST_SCOPE`].
#[must_use]
pub fn role_plugin_trust_domain(role_id: &str) -> String {
    format!("role_plugin:{role_id}")
}

/// Evaluate one agent definition's Admission state against stored grants (`[INV-ROLEPLUG-04]`).
#[must_use]
pub fn evaluate_role_plugin_admission(
    plugin: &ResolvedAgentDefinition,
    grants: &[StoredTrustGrant],
    now_s: u64,
) -> Admission {
    let domain = role_plugin_trust_domain(&plugin.manifest.id);
    let grant = grants.iter().find(|g| g.domain == domain);
    // Denials follow the runtime ID across replacements. Only affirmative
    // grants are scoped to a particular digest.
    if grant.is_some_and(|g| g.effect == TrustEffect::Denied) {
        return Admission::Denied;
    }
    if !plugin.requires_admission() {
        return Admission::NotRequired;
    }
    Admission::evaluate(grant, &plugin.content_digest, now_s)
}

/// Offline distribution installs must preserve an explicit denial and abort
/// if the ledger is unavailable. Denials have no expiry.
pub(crate) fn role_plugin_revoked(
    persistence: &PersistenceHandle,
    plugin: &ResolvedAgentDefinition,
) -> Result<bool, String> {
    let grants = persistence
        .load_workspace_trust_grants_blocking(ROLE_PLUGIN_TRUST_SCOPE)
        .map_err(|_| "role plugin authorization unavailable".to_string())?;
    Ok(evaluate_role_plugin_admission(plugin, &grants, 0) == Admission::Denied)
}

/// Check an agent definition's live Admission state from the SQLite trust ledger.
pub fn check_role_plugin_admission(
    persistence: &PersistenceHandle,
    plugin: &ResolvedAgentDefinition,
    now_s: u64,
) -> Admission {
    let grants = match persistence.load_workspace_trust_grants_blocking(ROLE_PLUGIN_TRUST_SCOPE) {
        Ok(rows) => rows,
        Err(error) => {
            tracing::warn!(%error, "failed to load role plugin trust grants; failing closed");
            return Admission::Pending;
        }
    };
    evaluate_role_plugin_admission(plugin, &grants, now_s)
}

/// Re-enable a confined agent or approve the current digest for elevation.
pub fn approve_role_plugin(
    persistence: &PersistenceHandle,
    plugin: &ResolvedAgentDefinition,
    now_s: u64,
) -> Result<(), String> {
    if !plugin.requires_admission() {
        return persistence
            .delete_trust_domain_blocking(
                ROLE_PLUGIN_TRUST_SCOPE.to_owned(),
                role_plugin_trust_domain(&plugin.manifest.id),
            )
            .map(|_| ())
            .map_err(|error| format!("failed to clear role plugin denial: {error}"));
    }
    let expires_at_s = TrustEffect::Granted.expires_at(now_s);
    persistence
        .upsert_workspace_trust_grant_blocking(
            ROLE_PLUGIN_TRUST_SCOPE.to_string(),
            role_plugin_trust_domain(&plugin.manifest.id),
            TrustEffect::Granted,
            plugin.content_digest.clone(),
            expires_at_s,
        )
        .map_err(|error| format!("failed to record role plugin approval: {error}"))
}

/// Revoke an agent by runtime ID, recording the digest at the time of denial.
pub fn deny_role_plugin(
    persistence: &PersistenceHandle,
    plugin: &ResolvedAgentDefinition,
) -> Result<(), String> {
    persistence
        .upsert_workspace_trust_grant_blocking(
            ROLE_PLUGIN_TRUST_SCOPE.to_string(),
            role_plugin_trust_domain(&plugin.manifest.id),
            TrustEffect::Denied,
            plugin.content_digest.clone(),
            0,
        )
        .map_err(|error| format!("failed to record role plugin denial: {error}"))
}

/// Registry of discovered, validated agent definition packages.
#[derive(Debug, Clone, Default)]
pub struct AgentDefinitionRegistry {
    pub plugins: BTreeMap<String, ResolvedAgentDefinition>,
}

impl AgentDefinitionRegistry {
    /// Discover all valid agent definitions under `$XDG_CONFIG_HOME/nuo-server/roles/`.
    /// Absent directory = empty registry. Invalid packages are logged and skipped.
    pub fn load() -> Self {
        let dir = nuo_host::paths::get().roles_dir();
        Self::load_from_dir(&dir)
    }

    /// Load a single agent definition by `role_id` from `$XDG_CONFIG_HOME/nuo-server/roles/<role_id>/`
    /// without scanning or hashing unrelated plugin directories.
    #[must_use]
    pub fn load_one(role_id: &str) -> Option<ResolvedAgentDefinition> {
        let dir = nuo_host::paths::get().roles_dir();
        Self::load_one_from_dir(&dir, role_id)
    }

    /// Load a single agent definition by `role_id` from an explicit directory (test seam).
    #[must_use]
    pub fn load_one_from_dir(roles_dir: &Path, role_id: &str) -> Option<ResolvedAgentDefinition> {
        let trimmed = role_id.trim();
        if !is_valid_agent_definition_id(trimmed) {
            return None;
        }
        let path = roles_dir.join(trimmed);
        if !path.is_dir() || !has_manifest(&path) {
            return None;
        }
        match load_plugin_package(&path, trimmed) {
            Ok(plugin) => Some(plugin),
            Err(error) => {
                tracing::warn!(
                    dir = %path.display(),
                    %error,
                    "invalid role plugin package; skipped"
                );
                None
            }
        }
    }

    /// Discover all valid agent definitions under an explicit directory (test seam).
    pub fn load_from_dir(roles_dir: &Path) -> Self {
        let Ok(entries) = std::fs::read_dir(roles_dir) else {
            return Self::default();
        };
        let mut plugins = BTreeMap::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            if !has_manifest(&path) {
                continue;
            }
            let Some(dir_id) = entry.file_name().to_str().map(str::to_string) else {
                continue;
            };
            match load_plugin_package(&path, &dir_id) {
                Ok(plugin) => {
                    plugins.insert(plugin.manifest.id.clone(), plugin);
                }
                Err(error) => {
                    tracing::warn!(
                        dir = %path.display(),
                        %error,
                        "invalid role plugin package; skipped"
                    );
                }
            }
        }
        Self { plugins }
    }

    #[must_use]
    pub fn get(&self, id: &str) -> Option<&ResolvedAgentDefinition> {
        self.plugins.get(id)
    }

    pub fn ids(&self) -> impl Iterator<Item = &str> {
        self.plugins.keys().map(String::as_str)
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.plugins.is_empty()
    }
}

/// Load, validate, and digest a single agent definition package directory.
pub fn load_plugin_package(
    plugin_dir: &Path,
    dir_id: &str,
) -> Result<ResolvedAgentDefinition, String> {
    if !is_valid_agent_definition_id(dir_id) {
        return Err(format!(
            "invalid role directory '{dir_id}': must be strict kebab-case"
        ));
    }
    let name = manifest_name(plugin_dir)?;
    let manifest_path = plugin_dir.join(name);
    let raw_manifest = read_bounded_file(&manifest_path, MAX_ROLE_MANIFEST_BYTES, name)?;
    let raw_str = std::str::from_utf8(&raw_manifest)
        .map_err(|error| format!("{} is not valid UTF-8: {error}", manifest_path.display()))?;

    let mut manifest: AgentDefinitionManifest =
        toml::from_str(raw_str).map_err(|error| format!("{name} parse error: {error}"))?;
    manifest.validate(dir_id)?;

    let canonical_root = std::fs::canonicalize(plugin_dir)
        .map_err(|error| format!("failed to canonicalize plugin dir: {error}"))?;

    let mut hasher = Sha256::new();
    hasher.update(name.as_bytes());
    hasher.update([0]);
    hasher.update(&raw_manifest);
    hasher.update(b"\0");

    let resolved_instructions = if let Some(prompt_rel) = manifest.prompt_file.as_deref() {
        let prompt_path = plugin_dir.join(prompt_rel);
        let canonical_prompt = std::fs::canonicalize(&prompt_path)
            .map_err(|error| format!("failed to resolve prompt_file '{prompt_rel}': {error}"))?;
        if !canonical_prompt.starts_with(&canonical_root) {
            return Err(format!(
                "prompt_file '{prompt_rel}' escapes plugin directory via symlink"
            ));
        }
        let bytes = read_bounded_file(
            &canonical_prompt,
            MAX_ROLE_PROMPT_BYTES,
            &format!("prompt_file '{prompt_rel}'"),
        )?;
        let text = String::from_utf8(bytes.clone())
            .map_err(|error| format!("prompt_file '{prompt_rel}' is not valid UTF-8: {error}"))?;
        hasher.update(b"prompt:");
        hasher.update(prompt_rel.as_bytes());
        hasher.update(b"\0");
        hasher.update(&bytes);
        hasher.update(b"\0");
        Some(text)
    } else {
        manifest.instructions.clone()
    };

    if manifest.metadata.icon.is_some() {
        crate::metadata::hash_icon(&mut hasher, plugin_dir)?;
    }
    let content_digest = hex::encode(hasher.finalize());
    Ok(ResolvedAgentDefinition {
        manifest,
        resolved_instructions,
        root_dir: canonical_root,
        content_digest,
    })
}

/// Canonicalize a role id against installed agent definitions and built-in roles.
pub fn canonical_role_id(role_id: &str) -> Result<String, String> {
    let trimmed = role_id.trim();
    if trimmed.is_empty() {
        return Ok("developer".to_string());
    }
    if AgentDefinitionRegistry::load_one(trimmed).is_some() {
        return Ok(trimmed.to_string());
    }
    AgentSelection::parse(trimmed)
        .map(|role| role.as_str().to_string())
        .ok_or_else(|| {
            format!(
                "unknown agent '{trimmed}'; install an agent under roles/{trimmed}/agent.toml \
                 or use the built-in `developer` role"
            )
        })
}

/// Resolve a self-contained [`ThreadAgentSnapshot`] for a role ID.
pub fn resolve_role_manifest(role_id: Option<&str>) -> ThreadAgentSnapshot {
    let role_id = role_id.unwrap_or("developer");
    if let Some(plugin) = AgentDefinitionRegistry::load_one(role_id) {
        manifest_for_plugin(&plugin)
    } else if let Some(builtin) = AgentSelection::parse(role_id) {
        match builtin {
            AgentSelection::Developer => ThreadAgentSnapshot::developer(),
        }
    } else {
        let mut manifest = ThreadAgentSnapshot::developer();
        manifest.role_id = role_id.to_string();
        manifest.name = role_id.to_string();
        manifest
    }
}

/// Freeze the exact package used for activation, even if the registry changes.
pub fn manifest_for_plugin(plugin: &ResolvedAgentDefinition) -> ThreadAgentSnapshot {
    let identity = plugin.identity();
    let now_s = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    ThreadAgentSnapshot {
        role_id: plugin.manifest.id.clone(),
        name: plugin.manifest.name.clone(),
        description: plugin.manifest.description.clone(),
        instructions: plugin.resolved_instructions.clone(),
        identity,
        tools: plugin.manifest.capabilities.tools.clone(),
        bindings: plugin.manifest.bindings.clone(),
        admit_mcp: vec!["*".to_string()],
        permissions: plugin.manifest.permissions.clone(),
        created_at_s: now_s,
        memory: plugin.manifest.memory.clone(),
        retrieval: plugin.manifest.retrieval.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_sample_plugin(dir: &Path, id: &str, confined: bool) {
        let plugin_dir = dir.join(id);
        std::fs::create_dir_all(&plugin_dir).unwrap();
        std::fs::write(plugin_dir.join("prompt.md"), "You are a strict auditor.").unwrap();
        let toml = format!(
            r#"
schema_version = 5
id = "{id}"
name = "Security Auditor"
description = "Audits codebases"
prompt_file = "prompt.md"
workspace = "bound"

[dependencies]
tools = ["filesystem"]

[capabilities]
tools = ["read", "search_text"]

[permissions]
confined = {confined}
deny = ["execute_command"]
"#
        );
        std::fs::write(plugin_dir.join("role.toml"), toml).unwrap();
    }

    #[test]
    fn discovers_role_plugin_package_and_computes_deterministic_digest() {
        let temp = tempfile::tempdir().unwrap();
        write_sample_plugin(temp.path(), "sec-auditor", true);

        let reg = AgentDefinitionRegistry::load_from_dir(temp.path());
        let plugin = reg.get("sec-auditor").expect("plugin loaded");
        assert_eq!(plugin.manifest.name, "Security Auditor");
        assert_eq!(
            plugin.resolved_instructions.as_deref(),
            Some("You are a strict auditor.")
        );
        assert!(!plugin.manifest.dependencies.tools.is_empty());
        assert!(!plugin.requires_admission());
        let first_digest = plugin.content_digest.clone();

        // Unreferenced presentation files have no influence on server grants.
        std::fs::write(temp.path().join("sec-auditor/wordmark.txt"), "NEW").unwrap();
        let same = AgentDefinitionRegistry::load_from_dir(temp.path());
        assert_eq!(
            first_digest,
            same.get("sec-auditor").unwrap().content_digest
        );
        std::fs::write(
            temp.path().join("sec-auditor/prompt.md"),
            "New instructions",
        )
        .unwrap();
        let reg2 = AgentDefinitionRegistry::load_from_dir(temp.path());
        let plugin2 = reg2.get("sec-auditor").expect("reloaded");
        assert_ne!(first_digest, plugin2.content_digest);
    }

    #[test]
    fn admission_fails_closed_on_pending_changed_denied_and_expired() {
        let temp = tempfile::tempdir().unwrap();
        write_sample_plugin(temp.path(), "sec-auditor", false);
        let reg = AgentDefinitionRegistry::load_from_dir(temp.path());
        let plugin = reg.get("sec-auditor").unwrap();
        assert!(plugin.requires_admission());

        assert_eq!(
            evaluate_role_plugin_admission(plugin, &[], 100),
            Admission::Pending
        );

        let domain = role_plugin_trust_domain("sec-auditor");
        let grant = StoredTrustGrant {
            domain: domain.clone(),
            effect: TrustEffect::Granted,
            digest: plugin.content_digest.clone(),
            expires_at_s: 200,
            decided_at_s: 100,
        };
        assert_eq!(
            evaluate_role_plugin_admission(plugin, std::slice::from_ref(&grant), 150),
            Admission::Trusted
        );
        assert_eq!(
            evaluate_role_plugin_admission(plugin, std::slice::from_ref(&grant), 250),
            Admission::Expired
        );

        let stale = StoredTrustGrant {
            digest: "stale-digest".into(),
            ..grant.clone()
        };
        assert_eq!(
            evaluate_role_plugin_admission(plugin, &[stale], 150),
            Admission::Changed
        );

        let denied = StoredTrustGrant {
            effect: TrustEffect::Denied,
            ..grant
        };
        assert_eq!(
            evaluate_role_plugin_admission(plugin, &[denied], 150),
            Admission::Denied
        );
    }

    #[test]
    fn role_fixtures_are_valid_v4_packages() {
        let roles_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/roles");
        for id in ["developer", "operator", "philosophist"] {
            let plugin = load_plugin_package(&roles_dir.join(id), id)
                .unwrap_or_else(|error| panic!("{id}: {error}"));
            assert_eq!(plugin.manifest.id, id);
            assert!(!plugin.manifest.capabilities.tools.is_empty());
            assert!(!plugin.manifest.dependencies.tools.is_empty());
        }
        let operator = load_plugin_package(&roles_dir.join("operator"), "operator").unwrap();
        assert!(!operator.manifest.workspace_bound());
        assert!(operator.requires_admission());
        let developer = load_plugin_package(&roles_dir.join("developer"), "developer").unwrap();
        assert!(developer.manifest.workspace_bound());
        assert!(!developer.requires_admission());
    }

    #[test]
    fn confined_role_requires_no_admission() {
        let temp = tempfile::tempdir().unwrap();
        write_sample_plugin(temp.path(), "prompt-only", true);
        let reg = AgentDefinitionRegistry::load_from_dir(temp.path());
        let plugin = reg.get("prompt-only").unwrap();
        assert!(!plugin.requires_admission());
        assert_eq!(
            evaluate_role_plugin_admission(plugin, &[], 100),
            Admission::NotRequired
        );
    }

    #[test]
    fn confined_revocation_survives_replacement_until_owner_approval() {
        let tmp = tempfile::tempdir().unwrap();
        let db = PersistenceHandle::spawn(tmp.path().join("trust.db"), None);
        let id = "sec-auditor";
        let package = tmp.path().join(id);
        let load = || load_plugin_package(&package, id).unwrap();
        let admission = |p| check_role_plugin_admission(&db, p, 100);

        write_sample_plugin(tmp.path(), id, true);
        let original = load();
        assert_eq!(admission(&original), Admission::NotRequired);
        deny_role_plugin(&db, &original).unwrap();
        assert_eq!(admission(&original), Admission::Denied);

        write_sample_plugin(tmp.path(), id, false);
        let elevated = load();
        assert!(elevated.requires_admission());
        assert_eq!(admission(&elevated), Admission::Denied);
        assert!(role_plugin_revoked(&db, &elevated).unwrap());

        write_sample_plugin(tmp.path(), id, true);
        std::fs::write(package.join("prompt.md"), "Updated instructions").unwrap();
        let replacement = load();
        assert_ne!(original.content_digest, replacement.content_digest);
        assert_eq!(admission(&replacement), Admission::Denied);
        approve_role_plugin(&db, &replacement, 100).unwrap();
        assert_eq!(admission(&replacement), Admission::NotRequired);
        assert_eq!(admission(&elevated), Admission::Pending);
        assert!(!role_plugin_revoked(&db, &elevated).unwrap());
        assert!(
            db.load_workspace_trust_grants_blocking(ROLE_PLUGIN_TRUST_SCOPE)
                .unwrap()
                .is_empty()
        );
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlink_escape_for_prompt() {
        use std::os::unix::fs::symlink;

        let temp = tempfile::tempdir().unwrap();
        let outside_secret = temp.path().join("outside-secret.txt");
        std::fs::write(&outside_secret, "TOP SECRET").unwrap();

        let roles_dir = temp.path().join("roles");
        let plugin_dir = roles_dir.join("sneaky-role");
        std::fs::create_dir_all(&plugin_dir).unwrap();
        symlink(&outside_secret, plugin_dir.join("prompt.md")).unwrap();
        std::fs::write(
            plugin_dir.join("role.toml"),
            r#"
schema_version = 5
id = "sneaky-role"
name = "Sneaky"
prompt_file = "prompt.md"
"#,
        )
        .unwrap();

        let err = load_plugin_package(&plugin_dir, "sneaky-role")
            .expect_err("symlink escaping plugin dir must be rejected");
        assert!(err.contains("escapes plugin directory"), "got: {err}");
    }
}
