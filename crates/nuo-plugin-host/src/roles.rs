//! Role Plugin discovery, deterministic content digesting, and Admission
//! evaluation.
//!
//! Roles are self-contained declarative package directories under
//! `$XDG_CONFIG_HOME/nuo-server/roles/<role-id>/`:
//!
//! ```text
//! roles/<role-id>/
//!   role.toml          # Required RolePluginManifest (schema v4, closed)
//!   prompt.md          # Optional prompt_file
//!   wordmark.txt       # Optional TUI wordmark asset
//! ```
//!
//! The legacy flat `roles.toml` file is retired (`[INV-ROLEPLUG-01]`).
//! Admission grants reuse `workspace_trust_grants` under the dedicated scope
//! [`ROLE_PLUGIN_TRUST_SCOPE`] (`[INV-ROLEPLUG-04]`, `[INV-SEC-31]`).

use nuo_trust::Admission;
use std::collections::BTreeMap;
use std::path::Path;

use nuo_protocol::{
    MainAgentRole, ResolvedRolePlugin, RolePluginManifest, ThreadRoleManifest, is_valid_role_id,
};
use sha2::{Digest, Sha256};

use nuo_persistence::db::PersistenceHandle;
use nuo_trust::{StoredTrustGrant, TrustEffect};

/// Dedicated `workspace_trust_grants.workspace_key` for Role Plugin Admission.
pub const ROLE_PLUGIN_TRUST_SCOPE: &str = "__role_plugins__";

const MAX_ROLE_MANIFEST_BYTES: u64 = 256 * 1024;
const MAX_ROLE_PROMPT_BYTES: u64 = 512 * 1024;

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

/// Trust domain key for one Role Plugin inside [`ROLE_PLUGIN_TRUST_SCOPE`].
#[must_use]
pub fn role_plugin_trust_domain(role_id: &str) -> String {
    format!("role_plugin:{role_id}")
}

/// Evaluate one Role Plugin's Admission state against stored grants (`[INV-ROLEPLUG-04]`).
#[must_use]
pub fn evaluate_role_plugin_admission(
    plugin: &ResolvedRolePlugin,
    grants: &[StoredTrustGrant],
    now_s: u64,
) -> Admission {
    if !plugin.requires_admission() {
        return Admission::NotRequired;
    }
    let domain = role_plugin_trust_domain(&plugin.manifest.id);
    Admission::evaluate(
        grants.iter().find(|g| g.domain == domain),
        &plugin.content_digest,
        now_s,
    )
}

/// Check a Role Plugin's live Admission state from the SQLite trust ledger.
pub fn check_role_plugin_admission(
    persistence: &PersistenceHandle,
    plugin: &ResolvedRolePlugin,
    now_s: u64,
) -> Admission {
    if !plugin.requires_admission() {
        return Admission::NotRequired;
    }
    let grants = match persistence.load_workspace_trust_grants_blocking(ROLE_PLUGIN_TRUST_SCOPE) {
        Ok(rows) => rows,
        Err(error) => {
            tracing::warn!(%error, "failed to load role plugin trust grants; failing closed");
            return Admission::Pending;
        }
    };
    evaluate_role_plugin_admission(plugin, &grants, now_s)
}

/// Approve (admit) a Role Plugin's current `content_digest` in one SQL statement.
pub fn approve_role_plugin(
    persistence: &PersistenceHandle,
    plugin: &ResolvedRolePlugin,
    now_s: u64,
) -> Result<(), String> {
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

/// Deny / revoke a Role Plugin's current `content_digest` in one SQL statement.
pub fn deny_role_plugin(
    persistence: &PersistenceHandle,
    plugin: &ResolvedRolePlugin,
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

/// Registry of discovered, validated Role Plugin packages.
#[derive(Debug, Clone, Default)]
pub struct RolePluginRegistry {
    pub plugins: BTreeMap<String, ResolvedRolePlugin>,
}

impl RolePluginRegistry {
    /// Discover all valid Role Plugins under `$XDG_CONFIG_HOME/nuo-server/roles/`.
    /// Absent directory = empty registry. Invalid packages are logged and skipped.
    pub fn load() -> Self {
        let dir = nuo_host::paths::get().roles_dir();
        Self::load_from_dir(&dir)
    }

    /// Load a single Role Plugin by `role_id` from `$XDG_CONFIG_HOME/nuo-server/roles/<role_id>/`
    /// without scanning or hashing unrelated plugin directories.
    #[must_use]
    pub fn load_one(role_id: &str) -> Option<ResolvedRolePlugin> {
        let dir = nuo_host::paths::get().roles_dir();
        Self::load_one_from_dir(&dir, role_id)
    }

    /// Load a single Role Plugin by `role_id` from an explicit directory (test seam).
    #[must_use]
    pub fn load_one_from_dir(roles_dir: &Path, role_id: &str) -> Option<ResolvedRolePlugin> {
        let trimmed = role_id.trim();
        if !is_valid_role_id(trimmed) {
            return None;
        }
        let path = roles_dir.join(trimmed);
        if !path.is_dir() || !path.join("role.toml").is_file() {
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

    /// Discover all valid Role Plugins under an explicit directory (test seam).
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
            let manifest_path = path.join("role.toml");
            if !manifest_path.is_file() {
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
    pub fn get(&self, id: &str) -> Option<&ResolvedRolePlugin> {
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

/// Load, validate, and digest a single Role Plugin package directory.
pub fn load_plugin_package(plugin_dir: &Path, dir_id: &str) -> Result<ResolvedRolePlugin, String> {
    if !is_valid_role_id(dir_id) {
        return Err(format!(
            "invalid role directory '{dir_id}': must be strict kebab-case"
        ));
    }
    let manifest_path = plugin_dir.join("role.toml");
    let raw_manifest = read_bounded_file(&manifest_path, MAX_ROLE_MANIFEST_BYTES, "role.toml")?;
    let raw_str = std::str::from_utf8(&raw_manifest)
        .map_err(|error| format!("{} is not valid UTF-8: {error}", manifest_path.display()))?;

    let mut manifest: RolePluginManifest =
        toml::from_str(raw_str).map_err(|error| format!("role.toml parse error: {error}"))?;
    manifest.validate(dir_id)?;

    let canonical_root = std::fs::canonicalize(plugin_dir)
        .map_err(|error| format!("failed to canonicalize plugin dir: {error}"))?;

    let mut hasher = Sha256::new();
    hasher.update(b"role.toml\0");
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

    if let Some(rel) = manifest.wordmark_file().map(str::to_owned) {
        let file = plugin_dir
            .join(&rel)
            .canonicalize()
            .map_err(|e| e.to_string())?;
        if !file.starts_with(&canonical_root) {
            return Err("wordmark escapes package".into());
        }
        let bytes = read_bounded_file(&file, MAX_ROLE_PROMPT_BYTES, "wordmark")?;
        std::str::from_utf8(&bytes).map_err(|e| e.to_string())?;
        hasher.update(b"wordmark:");
        hasher.update(rel.as_bytes());
        hasher.update(b"\0");
        hasher.update(&bytes);
        hasher.update(b"\0");
    }

    let content_digest = hex::encode(hasher.finalize());
    Ok(ResolvedRolePlugin {
        manifest,
        resolved_instructions,
        root_dir: canonical_root,
        content_digest,
    })
}

/// Canonicalize a role id against installed Role Plugins and built-in roles.
pub fn canonical_role_id(role_id: &str) -> Result<String, String> {
    let trimmed = role_id.trim();
    if trimmed.is_empty() {
        return Ok("developer".to_string());
    }
    if RolePluginRegistry::load_one(trimmed).is_some() {
        return Ok(trimmed.to_string());
    }
    MainAgentRole::parse(trimmed)
        .map(|role| role.as_str().to_string())
        .ok_or_else(|| {
            format!(
                "unknown role '{trimmed}'; install a role plugin under roles/{trimmed}/role.toml \
                 or use the built-in `developer` role"
            )
        })
}

/// Resolve a self-contained [`ThreadRoleManifest`] for a role ID.
pub fn resolve_role_manifest(role_id: Option<&str>) -> ThreadRoleManifest {
    let role_id = role_id.unwrap_or("developer");
    if let Some(plugin) = RolePluginRegistry::load_one(role_id) {
        manifest_for_plugin(&plugin)
    } else if let Some(builtin) = MainAgentRole::parse(role_id) {
        match builtin {
            MainAgentRole::Developer => ThreadRoleManifest::developer(),
        }
    } else {
        let mut manifest = ThreadRoleManifest::developer();
        manifest.role_id = role_id.to_string();
        manifest.name = role_id.to_string();
        manifest
    }
}

/// Freeze the exact package used for activation, even if the registry changes.
pub fn manifest_for_plugin(plugin: &ResolvedRolePlugin) -> ThreadRoleManifest {
    let identity = plugin.identity();
    let now_s = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    ThreadRoleManifest {
        role_id: plugin.manifest.id.clone(),
        name: plugin.manifest.name.clone(),
        description: plugin.manifest.description.clone(),
        instructions: plugin.resolved_instructions.clone(),
        identity,
        tools: plugin.manifest.capabilities.tools.clone(),
        admit_mcp: vec!["*".to_string()],
        permissions: plugin.manifest.permissions.clone(),
        created_at_s: now_s,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_sample_plugin(dir: &Path, id: &str, confined: bool) {
        let plugin_dir = dir.join(id);
        std::fs::create_dir_all(&plugin_dir).unwrap();
        std::fs::write(plugin_dir.join("prompt.md"), "You are a strict auditor.").unwrap();
        std::fs::write(plugin_dir.join("wordmark.txt"), "AUDITOR").unwrap();
        let toml = format!(
            r#"
schema_version = 4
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

[entry]
tagline = "Audit"
accent = "focus"

[entry.tui]
wordmark_file = "wordmark.txt"
"#
        );
        std::fs::write(plugin_dir.join("role.toml"), toml).unwrap();
    }

    #[test]
    fn discovers_role_plugin_package_and_computes_deterministic_digest() {
        let temp = tempfile::tempdir().unwrap();
        write_sample_plugin(temp.path(), "sec-auditor", true);

        let reg = RolePluginRegistry::load_from_dir(temp.path());
        let plugin = reg.get("sec-auditor").expect("plugin loaded");
        assert_eq!(plugin.manifest.name, "Security Auditor");
        assert_eq!(
            plugin.resolved_instructions.as_deref(),
            Some("You are a strict auditor.")
        );
        assert!(!plugin.manifest.dependencies.tools.is_empty());
        assert!(!plugin.requires_admission());
        let first_digest = plugin.content_digest.clone();

        // Mutating referenced assets changes the digest deterministically.
        std::fs::write(temp.path().join("sec-auditor/wordmark.txt"), "NEW").unwrap();
        let reg2 = RolePluginRegistry::load_from_dir(temp.path());
        let plugin2 = reg2.get("sec-auditor").expect("reloaded");
        assert_ne!(first_digest, plugin2.content_digest);
    }

    #[test]
    fn admission_fails_closed_on_pending_changed_denied_and_expired() {
        let temp = tempfile::tempdir().unwrap();
        write_sample_plugin(temp.path(), "sec-auditor", false);
        let reg = RolePluginRegistry::load_from_dir(temp.path());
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
        let reg = RolePluginRegistry::load_from_dir(temp.path());
        let plugin = reg.get("prompt-only").unwrap();
        assert!(!plugin.requires_admission());
        assert_eq!(
            evaluate_role_plugin_admission(plugin, &[], 100),
            Admission::NotRequired
        );
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlink_escape_for_prompt_and_wordmark() {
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
schema_version = 4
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
