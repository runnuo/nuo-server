//! Provider Plugin discovery, deterministic content digesting, and Admission
//! evaluation.
//!
//! User- and community-installed providers live as self-contained package
//! directories under `$XDG_CONFIG_HOME/nuo-server/providers/<provider-id>/`:
//!
//! ```text
//! providers/<provider-id>/
//!   provider.toml      # Required ProviderPluginManifest
//!   plugin.wasm        # Optional Core WASM extension module
//! ```
//!
//! Admission grants reuse `workspace_trust_grants` under the dedicated scope
//! [`PROVIDER_PLUGIN_TRUST_SCOPE`]. Pure-declarative plugins (no WASM module
//! and no elevated permissions) require no initial approval, but an explicit
//! denial blocks that provider ID until the owner clears it. Any plugin with
//! a WASM module or elevated permissions fails closed until explicitly approved
//! against its current SHA-256 content digest.

use nuo_trust::Admission;
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use nuo_protocol::{ProviderPluginManifest, ResolvedProviderPlugin, is_valid_provider_id};
use sha2::{Digest, Sha256};

use nuo_persistence::db::PersistenceHandle;
use nuo_trust::{StoredTrustGrant, TrustEffect};

/// Dedicated `workspace_trust_grants.workspace_key` for Provider Plugin Admission.
pub const PROVIDER_PLUGIN_TRUST_SCOPE: &str = "__provider_plugins__";

const MAX_PROVIDER_MANIFEST_BYTES: u64 = 256 * 1024;
const MAX_WASM_MODULE_BYTES: u64 = 16 * 1024 * 1024;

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

/// Trust domain key for one Provider Plugin inside [`PROVIDER_PLUGIN_TRUST_SCOPE`].
#[must_use]
pub fn provider_plugin_trust_domain(provider_id: &str) -> String {
    format!("provider_plugin:{provider_id}")
}

/// Evaluate one Provider Plugin's Admission state against stored grants.
#[must_use]
pub fn evaluate_provider_plugin_admission(
    plugin: &ResolvedProviderPlugin,
    grants: &[StoredTrustGrant],
    now_s: u64,
) -> Admission {
    let domain = provider_plugin_trust_domain(&plugin.manifest.id);
    let grant = grants.iter().find(|g| g.domain == domain);
    // Replacing a manifest, including adding elevated hooks, must not undo
    // the owner's decision to stop sending data to this provider.
    if grant.is_some_and(|g| g.effect == TrustEffect::Denied) {
        return Admission::Denied;
    }
    if !plugin.requires_admission() {
        return Admission::NotRequired;
    }
    Admission::evaluate(grant, &plugin.content_digest, now_s)
}

/// An explicit denial blocks chat even when no hook needs approval. Keep
/// read failures distinct from a missing grant, which allows plain chat.
pub fn provider_plugin_revoked(
    persistence: &PersistenceHandle,
    plugin: &ResolvedProviderPlugin,
) -> Result<bool, String> {
    let grants = persistence
        .load_workspace_trust_grants_blocking(PROVIDER_PLUGIN_TRUST_SCOPE)
        .map_err(|_| "provider plugin authorization unavailable".to_string())?;
    // Denials are not leases; time only affects affirmative grants.
    Ok(evaluate_provider_plugin_admission(plugin, &grants, 0) == Admission::Denied)
}

/// Check a Provider Plugin's live Admission state from the SQLite trust ledger.
pub fn check_provider_plugin_admission(
    persistence: &PersistenceHandle,
    plugin: &ResolvedProviderPlugin,
    now_s: u64,
) -> Admission {
    let grants = match persistence.load_workspace_trust_grants_blocking(PROVIDER_PLUGIN_TRUST_SCOPE)
    {
        Ok(rows) => rows,
        Err(error) => {
            tracing::warn!(%error, "failed to load provider plugin trust grants; failing closed");
            return Admission::Pending;
        }
    };
    evaluate_provider_plugin_admission(plugin, &grants, now_s)
}

/// Approve (admit) a Provider Plugin's current `content_digest`.
pub fn approve_provider_plugin(
    persistence: &PersistenceHandle,
    plugin: &ResolvedProviderPlugin,
    now_s: u64,
) -> Result<(), String> {
    if !plugin.requires_admission() {
        // Re-enable the declarative route without minting a grant for code.
        return persistence
            .delete_trust_domain_blocking(
                PROVIDER_PLUGIN_TRUST_SCOPE.to_owned(),
                provider_plugin_trust_domain(&plugin.manifest.id),
            )
            .map(|_| ())
            .map_err(|error| format!("failed to clear provider plugin denial: {error}"));
    }
    let expires_at_s = TrustEffect::Granted.expires_at(now_s);
    persistence
        .upsert_workspace_trust_grant_blocking(
            PROVIDER_PLUGIN_TRUST_SCOPE.to_string(),
            provider_plugin_trust_domain(&plugin.manifest.id),
            TrustEffect::Granted,
            plugin.content_digest.clone(),
            expires_at_s,
        )
        .map_err(|error| format!("failed to record provider plugin approval: {error}"))
}

/// Revoke a provider until explicit approval or removal of the package.
pub fn deny_provider_plugin(
    persistence: &PersistenceHandle,
    plugin: &ResolvedProviderPlugin,
) -> Result<(), String> {
    persistence
        .upsert_workspace_trust_grant_blocking(
            PROVIDER_PLUGIN_TRUST_SCOPE.to_string(),
            provider_plugin_trust_domain(&plugin.manifest.id),
            TrustEffect::Denied,
            plugin.content_digest.clone(),
            0,
        )
        .map_err(|error| format!("failed to record provider plugin denial: {error}"))
}

/// Registry of discovered, validated Provider Plugin packages.
#[derive(Debug, Clone, Default)]
pub struct ProviderPluginRegistry {
    pub plugins: BTreeMap<String, ResolvedProviderPlugin>,
}

/// The process snapshot [`ProviderPluginRegistry::load`] serves. Holds `Arc`s
/// internally (`wasm_bytes` is `Arc<[u8]>`), so handing it out clones pointers.
static SNAPSHOT: std::sync::RwLock<Option<Arc<ProviderPluginRegistry>>> =
    std::sync::RwLock::new(None);

impl ProviderPluginRegistry {
    /// Inspect the loaded registry while deriving routes, without performing
    /// discovery or opening a database for each model in the catalog.
    pub fn snapshot() -> Option<Arc<Self>> {
        SNAPSHOT.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// The installed package set, as a process snapshot.
    ///
    /// Scanning a package canonicalizes paths, parses `provider.toml`, and
    /// SHA-256s the whole `.wasm` module. Doing that per lookup put disk I/O and
    /// a multi-megabyte hash on every model request (the pipeline build and the
    /// transport-profile lookup each resolve the same plugin). The installed set
    /// changes only when an operator installs or removes a package, so the
    /// snapshot is taken once and re-taken on [`Self::reload`] — which
    /// `/provider reload` drives.
    ///
    /// Staleness is therefore explicit: a package copied into `providers/` by
    /// another process is not visible until a reload, and the loader never
    /// silently serves a half-read package.
    pub fn load() -> Arc<Self> {
        if let Some(snapshot) = Self::snapshot() {
            return snapshot;
        }
        Self::reload()
    }

    /// Re-scan the providers directory and replace the snapshot.
    pub fn reload() -> Arc<Self> {
        let dir = nuo_host::paths::get().providers_dir();
        Self::reload_from_dir(&dir)
    }

    /// Re-scan an explicit directory and replace the snapshot.
    ///
    /// The seam exists so a test can exercise snapshot semantics without
    /// installing a process-global paths override, which would race every other
    /// test that reads a path.
    pub fn reload_from_dir(providers_dir: &Path) -> Arc<Self> {
        let fresh = Arc::new(Self::load_from_dir(providers_dir));
        *SNAPSHOT.write().unwrap_or_else(|e| e.into_inner()) = Some(Arc::clone(&fresh));
        fresh
    }

    /// Look up one installed plugin in the snapshot.
    #[must_use]
    pub fn load_one(provider_id: &str) -> Option<ResolvedProviderPlugin> {
        Self::load().plugins.get(provider_id.trim()).cloned()
    }

    /// Load a single Provider Plugin from an explicit directory (test seam).
    #[must_use]
    pub fn load_one_from_dir(
        providers_dir: &Path,
        provider_id: &str,
    ) -> Option<ResolvedProviderPlugin> {
        let trimmed = provider_id.trim();
        if !is_valid_provider_id(trimmed) {
            return None;
        }
        let path = providers_dir.join(trimmed);
        if !path.is_dir() || !path.join("provider.toml").is_file() {
            return None;
        }
        match load_plugin_package(&path, trimmed) {
            Ok(plugin) => Some(plugin),
            Err(error) => {
                tracing::warn!(
                    dir = %path.display(),
                    %error,
                    "invalid provider plugin package; skipped"
                );
                None
            }
        }
    }

    /// Discover all valid Provider Plugins under an explicit directory (test seam).
    pub fn load_from_dir(providers_dir: &Path) -> Self {
        let Ok(entries) = std::fs::read_dir(providers_dir) else {
            return Self::default();
        };
        let mut plugins = BTreeMap::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            if !path.join("provider.toml").is_file() {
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
                        "invalid provider plugin package; skipped"
                    );
                }
            }
        }
        Self { plugins }
    }
}

pub fn load_plugin_package(
    package_dir: &Path,
    dir_id: &str,
) -> Result<ResolvedProviderPlugin, String> {
    let canonical_pkg = std::fs::canonicalize(package_dir).map_err(|error| {
        format!(
            "failed to canonicalize plugin dir {}: {error}",
            package_dir.display()
        )
    })?;
    let manifest_path = canonical_pkg.join("provider.toml");
    let canonical_manifest = std::fs::canonicalize(&manifest_path)
        .map_err(|error| format!("failed to canonicalize provider.toml: {error}"))?;
    if !canonical_manifest.starts_with(&canonical_pkg) {
        return Err("provider.toml symlink escapes plugin directory".to_string());
    }

    let manifest_bytes = read_bounded_file(
        &canonical_manifest,
        MAX_PROVIDER_MANIFEST_BYTES,
        "provider.toml",
    )?;
    let manifest_str = String::from_utf8(manifest_bytes.clone())
        .map_err(|error| format!("provider.toml is not valid UTF-8: {error}"))?;
    let mut manifest: ProviderPluginManifest = toml::from_str(&manifest_str)
        .map_err(|error| format!("failed to parse provider.toml: {error}"))?;
    manifest.validate(dir_id)?;

    let mut hasher = Sha256::new();
    hasher.update(b"provider_plugin_v1\0provider.toml\0");
    hasher.update((manifest_bytes.len() as u64).to_le_bytes());
    hasher.update(&manifest_bytes);

    if manifest.metadata.icon.is_some() {
        crate::metadata::hash_icon(&mut hasher, &canonical_pkg)?;
    }
    let wasm_bytes = if let Some(ref wasm_spec) = manifest.wasm {
        let wasm_path = canonical_pkg.join(&wasm_spec.module);
        let canonical_wasm = std::fs::canonicalize(&wasm_path).map_err(|error| {
            format!(
                "failed to resolve wasm module '{}': {error}",
                wasm_spec.module
            )
        })?;
        if !canonical_wasm.starts_with(&canonical_pkg) {
            return Err(format!(
                "wasm module '{}' escapes plugin directory",
                wasm_spec.module
            ));
        }
        let bytes = read_bounded_file(&canonical_wasm, MAX_WASM_MODULE_BYTES, &wasm_spec.module)?;
        hasher.update(b"\0wasm\0");
        hasher.update(wasm_spec.module.as_bytes());
        hasher.update(b"\0");
        hasher.update((bytes.len() as u64).to_le_bytes());
        hasher.update(&bytes);
        Some(Arc::<[u8]>::from(bytes))
    } else {
        None
    };

    let digest_bytes = hasher.finalize();
    let content_digest = hex_encode(&digest_bytes);

    Ok(ResolvedProviderPlugin {
        manifest,
        package_dir: canonical_pkg,
        content_digest,
        wasm_bytes,
    })
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn declarative_revocation_survives_replacement_until_owner_approval() {
        let tmp = tempfile::tempdir().unwrap();
        let db = PersistenceHandle::spawn(tmp.path().join("trust.db"), None);
        let package = tmp.path().join("my-relay");
        std::fs::create_dir(&package).unwrap();
        let load = |revision| {
            std::fs::write(
                package.join("provider.toml"),
                format!("schema_version=1\nid='my-relay'\nname='My Relay'\nroot_url='https://relay.example/v{revision}'\n"),
            )
            .unwrap();
            load_plugin_package(&package, "my-relay").unwrap()
        };
        let old = load(1);
        let admission = |p| check_provider_plugin_admission(&db, p, 100);
        assert_eq!(admission(&old), Admission::NotRequired);
        deny_provider_plugin(&db, &old).unwrap();
        assert_eq!(admission(&old), Admission::Denied);
        let replacement = load(2);
        assert_ne!(replacement.content_digest, old.content_digest);
        assert_eq!(admission(&replacement), Admission::Denied);
        let mut elevated = replacement.clone();
        elevated.manifest.permissions.raw_credential = true;
        assert!(elevated.requires_admission());
        assert_eq!(admission(&elevated), Admission::Denied);
        assert!(provider_plugin_revoked(&db, &elevated).unwrap());
        approve_provider_plugin(&db, &replacement, 100).unwrap();
        assert_eq!(admission(&replacement), Admission::NotRequired);
        assert_eq!(admission(&elevated), Admission::Pending);
        assert!(!provider_plugin_revoked(&db, &elevated).unwrap());
        assert!(
            db.load_workspace_trust_grants_blocking(PROVIDER_PLUGIN_TRUST_SCOPE)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn loads_declarative_and_wasm_provider_plugins_and_detects_digest_drift() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let pure_dir = tmp.path().join("my-relay");
        std::fs::create_dir_all(&pure_dir).unwrap();
        std::fs::write(
            pure_dir.join("provider.toml"),
            r#"
            schema_version = 1
            id = "my-relay"
            name = "My Relay"
            root_url = "https://relay.example.com/v1"
            default_protocol = "openai-chat-completions"
            models = ["my-model-1"]
            "#,
        )
        .unwrap();

        let wasm_dir = tmp.path().join("my-wasm-provider");
        std::fs::create_dir_all(&wasm_dir).unwrap();
        std::fs::write(
            wasm_dir.join("provider.toml"),
            r#"
            schema_version = 1
            id = "my-wasm-provider"
            name = "My WASM Provider"
            root_url = "https://wasm.example.com/v1"
            default_protocol = "openai-responses"

            [wasm]
            module = "plugin.wasm"
            hooks = ["fetch_usage"]

            [permissions]
            allow_domains = ["wasm.example.com"]
            "#,
        )
        .unwrap();
        std::fs::write(wasm_dir.join("plugin.wasm"), b"\x00asm\x01\x00\x00\x00").unwrap();

        let reg = ProviderPluginRegistry::load_from_dir(tmp.path());
        assert_eq!(reg.plugins.len(), 2);

        let pure = &reg.plugins["my-relay"];
        assert!(!pure.requires_admission());
        assert_eq!(
            evaluate_provider_plugin_admission(pure, &[], 100),
            Admission::NotRequired
        );

        let wasm = &reg.plugins["my-wasm-provider"];
        assert!(wasm.requires_admission());
        assert_eq!(
            evaluate_provider_plugin_admission(wasm, &[], 100),
            Admission::Pending
        );

        let grant = StoredTrustGrant {
            domain: provider_plugin_trust_domain("my-wasm-provider"),
            effect: TrustEffect::Granted,
            digest: wasm.content_digest.clone(),
            decided_at_s: 100,
            expires_at_s: 500,
        };
        assert_eq!(
            evaluate_provider_plugin_admission(wasm, std::slice::from_ref(&grant), 100),
            Admission::Trusted
        );
        assert_eq!(
            evaluate_provider_plugin_admission(wasm, &[grant], 600),
            Admission::Expired
        );

        // Mutating plugin.wasm changes content_digest -> fails closed as Changed.
        std::fs::write(wasm_dir.join("plugin.wasm"), b"\x00asm\x01\x00\x00\x00\x00").unwrap();
        let reloaded =
            ProviderPluginRegistry::load_one_from_dir(tmp.path(), "my-wasm-provider").unwrap();
        assert_ne!(reloaded.content_digest, wasm.content_digest);
    }

    /// The installed set is a snapshot: a lookup is a map read, and only
    /// `reload` re-reads the disk.
    ///
    /// Resolving a plugin used to canonicalize paths, parse `provider.toml`, and
    /// SHA-256 the module on every call, and the model path calls it twice per
    /// request. That cost is now paid once per scan.
    #[test]
    fn registry_lookups_serve_a_snapshot_until_reload() {
        let tmp = tempfile::tempdir().unwrap();
        let providers_dir = tmp.path().join("providers");
        let package = providers_dir.join("my-relay");
        std::fs::create_dir_all(&package).unwrap();
        std::fs::write(
            package.join("provider.toml"),
            r#"
            schema_version = 1
            id = "my-relay"
            name = "My Relay"
            root_url = "https://relay.example.com/v1"
            "#,
        )
        .unwrap();

        let first = ProviderPluginRegistry::reload_from_dir(&providers_dir);
        assert!(first.plugins.contains_key("my-relay"));
        assert!(
            Arc::ptr_eq(&first, &ProviderPluginRegistry::load()),
            "a lookup must reuse the snapshot, not re-scan"
        );

        // A package installed behind the process's back is invisible until a
        // reload: staleness is explicit rather than silently paid for per lookup.
        std::fs::create_dir_all(providers_dir.join("late-relay")).unwrap();
        std::fs::write(
            providers_dir.join("late-relay/provider.toml"),
            r#"
            schema_version = 1
            id = "late-relay"
            name = "Late Relay"
            root_url = "https://late.example.com/v1"
            "#,
        )
        .unwrap();
        assert!(
            !ProviderPluginRegistry::load()
                .plugins
                .contains_key("late-relay")
        );
        assert!(ProviderPluginRegistry::load_one("late-relay").is_none());

        let reloaded = ProviderPluginRegistry::reload_from_dir(&providers_dir);
        assert!(reloaded.plugins.contains_key("late-relay"));
        assert!(ProviderPluginRegistry::load_one("late-relay").is_some());
        assert!(
            Arc::ptr_eq(&reloaded, &ProviderPluginRegistry::load()),
            "reload replaces the snapshot served by later lookups"
        );
    }
}
