//! Package validation, digest-bound admission, staged installation and inventory.
use crate::{provider_plugins as providers, roles};
use nuo_persistence::db::PersistenceHandle;
use nuo_protocol::{
    PluginConfigSchema, PluginKind as Kind, is_valid_role_id,
    role_plugin::validate_relative_asset_path,
};
use nuo_trust::{Admission, TrustEffect};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
type Result<T> = std::result::Result<T, String>;
fn error(e: impl std::fmt::Display) -> String {
    e.to_string()
}
fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
pub fn root(kind: Kind) -> PathBuf {
    nuo_host::paths::get()
        .config_dir
        .join(format!("{}s", kind.as_str()))
}
const TOOL_SCOPE: &str = "__tool_plugins__";

pub struct Package {
    pub kind: Kind,
    pub id: String,
    pub digest: String,
    pub dir: PathBuf,
    pub manifest: Value,
    pub(crate) ui: std::collections::BTreeMap<String, nuo_protocol::ToolUi>,
    files: Vec<String>,
}
fn asset(dir: &Path, rel: &str) -> Result<PathBuf> {
    validate_relative_asset_path(rel)?;
    let path = dir.join(rel).canonicalize().map_err(error)?;
    if !path.starts_with(dir) || !path.is_file() {
        return Err(format!("invalid package file {rel}"));
    }
    Ok(path)
}
fn read_manifest(dir: &Path, kind: Kind, id: &str) -> Result<(PathBuf, String, Value)> {
    if !is_valid_role_id(id) || dir.is_symlink() {
        return Err(format!("invalid package {id}"));
    }
    let dir = dir.canonicalize().map_err(error)?;
    let path = asset(&dir, kind.manifest())?;
    if path.metadata().map_err(error)?.len() > 262144 {
        return Err("oversized manifest".into());
    }
    let raw = fs::read_to_string(path).map_err(error)?;
    let m: Value = toml::from_str(&raw).map_err(error)?;
    if m["id"] != id {
        return Err(format!("manifest ID differs from {id}"));
    }
    Ok((dir, raw, m))
}

pub fn inspect(dir: &Path, kind: Kind, id: &str) -> Result<Package> {
    let (dir, raw, m) = read_manifest(dir, kind, id)?;
    let mut files = vec![kind.manifest().to_owned()];
    let mut ui = Default::default();
    let digest = match kind {
        Kind::Provider => {
            let plugin = providers::load_plugin_package(&dir, id)?;
            if let Some(w) = plugin.manifest.wasm {
                files.push(w.module)
            }
            plugin.content_digest
        }
        Kind::Role => {
            let plugin = roles::load_plugin_package(&dir, id)?;
            if let Some(p) = plugin.manifest.prompt_file.as_deref() {
                files.push(p.to_owned())
            }
            plugin.content_digest
        }
        Kind::Tool => {
            if m["runtime"] != "stdio" || m["schema_version"] != 1 {
                return Err("unsupported tool runtime or schema".into());
            }
            let names = m["provides"]["tools"]
                .as_array()
                .ok_or("missing tool inventory")?;
            let mut seen = std::collections::HashSet::new();
            for name in names {
                let name = name.as_str().ok_or("invalid tool name")?;
                if !nuo_protocol::is_valid_tool_name(name) || !seen.insert(name) {
                    return Err("invalid or duplicate tool name".into());
                }
            }
            if names.is_empty() {
                return Err("empty tool inventory".into());
            }
            if m["command"].as_array().is_none_or(|cmd| cmd.len() != 1) {
                return Err("expected exactly one relative executable path".into());
            }
            let rel = m["command"][0].as_str().ok_or("missing tool command")?;
            if !rel.starts_with("bin/") || rel[4..].contains('/') {
                return Err("expected an executable directly under bin/".into());
            }
            let mut bin = fs::File::open(asset(&dir, rel)?).map_err(error)?;
            if !(1..=268435456).contains(&bin.metadata().map_err(error)?.len()) {
                return Err("invalid executable length".into());
            }
            // A package that declares configuration must declare it validly:
            // settings clients render this contract and readiness is computed
            // from it, so a half-valid schema is refused at install time
            // rather than surfaced as a broken settings page later.
            config_schema(&m)?;
            ui = tool_ui(&m)?;
            let mut hash = Sha256::new();
            hash.update(b"tool.toml\0");
            hash.update(raw.as_bytes());
            hash.update(b"\0bin:");
            hash.update(rel.as_bytes());
            hash.update(b"\0");
            let mut buf = [0; 32768];
            loop {
                let n = bin.read(&mut buf).map_err(error)?;
                if n == 0 {
                    break;
                }
                hash.update(&buf[..n])
            }
            hash.update(b"\0");
            files.push(rel.to_owned());
            format!("{:x}", hash.finalize())
        }
    };
    Ok(Package {
        kind,
        id: id.into(),
        digest,
        dir,
        manifest: m,
        ui,
        files,
    })
}

/// Recommendations belong to canonical tool names in the admitted manifest.
fn tool_ui(m: &Value) -> Result<std::collections::BTreeMap<String, nuo_protocol::ToolUi>> {
    let Some(ui) = m.get("ui") else {
        return Ok(Default::default());
    };
    let entries: std::collections::BTreeMap<String, nuo_protocol::ToolUi> =
        serde_json::from_value(ui.clone()).map_err(error)?;
    let tools = m["provides"]["tools"].as_array().ok_or("missing tools")?;
    for (name, entry) in &entries {
        if !tools.iter().any(|tool| tool.as_str() == Some(name)) || !entry.is_valid() {
            return Err(format!("invalid UI contract for {name}"));
        }
    }
    Ok(entries)
}

/// Parse the configuration schema a package manifest declares.
///
/// A plugin with no `config` table declares no configuration. A table that
/// does not deserialize or validate is an error, never silently ignored.
pub fn config_schema(manifest: &Value) -> std::result::Result<Option<PluginConfigSchema>, String> {
    let table = match manifest.get("config") {
        None | Some(Value::Null) => return Ok(None),
        Some(table) => table.clone(),
    };
    let schema: PluginConfigSchema =
        serde_json::from_value(table).map_err(|e| format!("invalid config schema: {e}"))?;
    schema.validate()?;
    Ok(Some(schema))
}

/// One installed tool package's configuration schema, by plugin id.
pub fn installed_tool_config_schema(id: &str) -> Option<PluginConfigSchema> {
    if !is_valid_role_id(id) {
        return None;
    }
    let path = root(Kind::Tool).join(id).join(Kind::Tool.manifest());
    let raw = fs::read_to_string(&path).ok()?;
    let manifest: Value = toml::from_str(&raw).ok()?;
    if manifest["id"] != id {
        return None;
    }
    config_schema(&manifest).ok().flatten()
}

/// The configuration schemas of every installed tool package, sorted by
/// plugin id.
///
/// Read straight from the installed manifests — no plugin process is started —
/// so a settings client can render every configurable plugin and the server
/// can compute readiness without mounting a session. A package that fails to
/// parse or validate is skipped with a warning: one broken package is
/// invisible, not fatal.
pub fn installed_tool_config_schemas() -> Vec<(String, PluginConfigSchema)> {
    let root = root(Kind::Tool);
    let Ok(entries) = fs::read_dir(&root) else {
        return Vec::new();
    };
    let mut ids: Vec<String> = entries
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.path().join(Kind::Tool.manifest()).is_file())
        .filter_map(|entry| entry.file_name().to_str().map(str::to_string))
        .filter(|id| is_valid_role_id(id))
        .collect();
    ids.sort();
    let mut schemas = Vec::new();
    for id in ids {
        let path = root.join(&id).join(Kind::Tool.manifest());
        let Ok(raw) = fs::read_to_string(&path) else {
            continue;
        };
        let Ok(manifest) = toml::from_str::<Value>(&raw) else {
            continue;
        };
        if manifest["id"] != id {
            continue;
        }
        match config_schema(&manifest) {
            Ok(Some(schema)) => schemas.push((id, schema)),
            Ok(None) => {}
            Err(error) => tracing::warn!(%id, %error, "tool plugin schema invalid; skipped"),
        }
    }
    schemas
}

fn tool_domain(id: &str) -> String {
    format!("tool_plugin:{id}")
}

impl Package {
    pub fn admission(&self, db: &PersistenceHandle) -> Result<&'static str> {
        Ok(match self.kind {
            Kind::Provider => providers::check_provider_plugin_admission(
                db,
                &providers::load_plugin_package(&self.dir, &self.id)?,
                now(),
            )
            .as_str(),
            Kind::Role => roles::check_role_plugin_admission(
                db,
                &roles::load_plugin_package(&self.dir, &self.id)?,
                now(),
            )
            .as_str(),
            Kind::Tool => {
                let grants = db
                    .load_workspace_trust_grants_blocking(TOOL_SCOPE)
                    .map_err(error)?;
                let domain = tool_domain(&self.id);
                Admission::evaluate(
                    grants.iter().find(|g| g.domain == domain),
                    &self.digest,
                    now(),
                )
                .as_str()
            }
        })
    }
    fn decide(&self, db: &PersistenceHandle, allow: bool) -> Result<()> {
        match self.kind {
            Kind::Provider => {
                let p = providers::load_plugin_package(&self.dir, &self.id)?;
                if p.content_digest != self.digest {
                    return Err("package changed".into());
                }
                if allow {
                    providers::approve_provider_plugin(db, &p, now())
                } else {
                    providers::deny_provider_plugin(db, &p)
                }
            }
            Kind::Role => {
                let p = roles::load_plugin_package(&self.dir, &self.id)?;
                if p.content_digest != self.digest {
                    return Err("package changed".into());
                }
                if allow {
                    roles::approve_role_plugin(db, &p, now())
                } else {
                    roles::deny_role_plugin(db, &p)
                }
            }
            Kind::Tool => {
                let effect = if allow {
                    TrustEffect::Granted
                } else {
                    TrustEffect::Denied
                };
                db.upsert_workspace_trust_grant_blocking(
                    TOOL_SCOPE.into(),
                    tool_domain(&self.id),
                    effect,
                    self.digest.clone(),
                    effect.expires_at(now()),
                )
                .map_err(error)
            }
        }
    }
    fn publish(&self, dest: &Path, db: Option<&PersistenceHandle>) -> Result<()> {
        fs::create_dir_all(dest).map_err(error)?;
        let stage = tempfile::tempdir_in(dest).map_err(error)?;
        let next = stage.path().join("new");
        for rel in &self.files {
            let source = asset(&self.dir, rel)?;
            let target = next.join(rel);
            fs::create_dir_all(target.parent().ok_or("missing parent")?).map_err(error)?;
            fs::copy(source, &target).map_err(error)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(
                    &target,
                    fs::Permissions::from_mode(if self.kind == Kind::Tool && rel != "tool.toml" {
                        0o755
                    } else {
                        0o644
                    }),
                )
                .map_err(error)?;
            }
        }
        let copy = inspect(&next, self.kind, &self.id)?;
        if copy.digest != self.digest {
            return Err("package changed while staging".into());
        }
        fs::write(next.join("package.sha256"), format!("{}\n", self.digest)).map_err(error)?;
        let target = dest.join(&self.id);
        let previous = stage.path().join("previous");
        if target.is_symlink() {
            return Err("refusing symlink destination".into());
        }
        if target.exists() {
            fs::rename(&target, &previous).map_err(error)?
        }
        let result = fs::rename(&next, &target).map_err(error).and_then(|()| {
            if let Some(db) = db {
                let installed = inspect(&target, self.kind, &self.id)?;
                if installed.digest != self.digest {
                    return Err("digest changed at installation".into());
                }
                installed.decide(db, true)?
            }
            Ok(())
        });
        if let Err(e) = result {
            if target.exists() {
                fs::rename(&target, &next).map_err(error)?
            }
            if previous.exists()
                && let Err(restore) = fs::rename(&previous, &target)
            {
                return Err(format!(
                    "{e}, restore failed: {restore}, backup in {}",
                    stage.keep().display()
                ));
            }
            return Err(e);
        }
        Ok(())
    }
}
#[derive(serde::Deserialize)]
struct Index {
    package: Vec<Pin>,
}
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Pin {
    id: String,
    sha256: String,
}

pub fn install(db: &PersistenceHandle, kind: Kind, src: &Path) -> Result<()> {
    let index: Index =
        toml::from_str(&fs::read_to_string(src.join("distributions.toml")).map_err(error)?)
            .map_err(error)?;
    let mut seen = std::collections::HashSet::new();
    let mut verified = Vec::new();
    for pin in index.package {
        let pkg = inspect(&src.join(&pin.id), kind, &pin.id)?;
        if !seen.insert(pin.id.clone()) || pkg.digest != pin.sha256 {
            return Err(format!("duplicate or digest mismatch {}", pin.id));
        }
        verified.push(pkg)
    }
    if verified.is_empty() {
        return Err("empty distribution".into());
    }
    for p in verified {
        p.publish(&root(kind), Some(db))?
    }
    Ok(())
}
pub fn pack(src: &Path, out: Option<&Path>) -> Result<String> {
    let kind = Kind::ALL
        .into_iter()
        .find(|k| src.join(k.manifest()).is_file())
        .ok_or("missing manifest")?;
    let id = src
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or("invalid package path")?;
    let p = inspect(src, kind, id)?;
    if let Some(out) = out {
        p.publish(out, None)?
    }
    Ok(json!({"kind":kind,"id":id,"digest":p.digest}).to_string())
}
pub fn decide(db: &PersistenceHandle, kind: Kind, id: &str, allow: bool) -> Result<String> {
    let p = inspect(&root(kind).join(id), kind, id)?;
    p.decide(db, allow)?;
    Ok(json!({"kind":kind,"id":id,"admission":p.admission(db)?,"digest":p.digest}).to_string())
}
pub fn inventory(db: &PersistenceHandle) -> Result<String> {
    let mut entries = Vec::new();
    for kind in Kind::ALL {
        let dir = root(kind);
        if !dir.exists() {
            continue;
        }
        for entry in fs::read_dir(dir).map_err(error)? {
            let path = entry.map_err(error)?.path();
            let Some(id) = path
                .file_name()
                .and_then(|n| n.to_str())
                .filter(|s| is_valid_role_id(s))
            else {
                continue;
            };
            if !path.join(kind.manifest()).is_file() {
                continue;
            }
            let p = match inspect(&path, kind, id) {
                Ok(p) => p,
                Err(e) => {
                    entries.push(json!({"id":id,"kind":kind,"admission":"invalid","error":e}));
                    continue;
                }
            };
            let m = &p.manifest;
            let runtime = match kind {
                Kind::Tool => "stdio",
                Kind::Role => "data",
                Kind::Provider if m["wasm"].is_object() => "wasm",
                _ => "declarative",
            };
            let details = match kind {
                Kind::Provider => m["root_url"].clone(),
                Kind::Role => m["dependencies"]["tools"].clone(),
                Kind::Tool => m["provides"]["tools"].clone(),
            };
            let mut row = json!({"id":id,"kind":kind,"name":m["name"],"version":m["version"],"description":m["description"],"runtime":runtime,"admission":p.admission(db)?,"digest":p.digest,"path":path,"details":[details.to_string()]});
            if kind == Kind::Provider {
                row["reload_pending"] = json!(
                    providers::ProviderPluginRegistry::load_one(id)
                        .is_none_or(|live| live.content_digest != p.digest)
                );
            }
            entries.push(row)
        }
    }
    entries.sort_by_key(|e| (e["kind"].to_string(), e["id"].to_string()));
    Ok(json!({"entries":entries}).to_string())
}

/// A process runs a private copy of the inspected executable. A later
/// installation cannot change either its bytes or its working directory.
pub struct Executable {
    db: PersistenceHandle,
    pub package: Package,
    pub path: PathBuf,
    _staging: tempfile::TempDir,
}
impl Executable {
    pub fn open(db: &PersistenceHandle, id: &str) -> Result<Self> {
        let source = inspect(&root(Kind::Tool).join(id), Kind::Tool, id)?;
        if source.admission(db)? != "trusted" {
            return Err(format!("untrusted tool {id}"));
        }
        let temp = tempfile::tempdir().map_err(error)?;
        source.publish(temp.path(), None)?;
        let path = asset(
            &temp.path().join(id),
            source.manifest["command"][0]
                .as_str()
                .ok_or("missing executable")?,
        )?;
        Ok(Self {
            db: db.clone(),
            package: source,
            path,
            _staging: temp,
        })
    }
    pub fn check(&self) -> Result<()> {
        let p = inspect(&self.package.dir, Kind::Tool, &self.package.id)?;
        if p.digest != self.package.digest || p.admission(&self.db)? != "trusted" {
            return Err("tool admission expired, revoked or changed".into());
        }
        Ok(())
    }
}

/// A retired role cannot pass admission inspection. Its bounded manifest
/// still identifies the installed directory for an explicit removal or
/// replacement. Never use this check on the incoming package or for grants.
fn check_removal(dir: &Path, kind: Kind, id: &str, force: bool) -> Result<()> {
    if force && kind == Kind::Role {
        let (_, _, manifest) = read_manifest(dir, kind, id)?;
        if let Some(version) = manifest["schema_version"].as_u64()
            && (1..u64::from(nuo_protocol::ROLE_PLUGIN_SCHEMA_VERSION)).contains(&version)
        {
            return Ok(());
        }
    }
    inspect(dir, kind, id).map(|_| ())
}

fn uninstall(db: &PersistenceHandle, kind: Kind, id: &str, force: bool) -> Result<()> {
    let dir = root(kind);
    let original = dir.join(id);
    check_removal(&original, kind, id, force)?;
    if kind == Kind::Tool && !force {
        let mut dependents = Vec::new();
        let roles = root(Kind::Role);
        if roles.exists() {
            for entry in fs::read_dir(roles).map_err(error)? {
                let path = entry.map_err(error)?.path();
                if !path.join("role.toml").is_file() {
                    continue;
                }
                let manifest: Value =
                    toml::from_str(&fs::read_to_string(path.join("role.toml")).map_err(error)?)
                        .map_err(error)?;
                if manifest["dependencies"]["tools"]
                    .as_array()
                    .is_some_and(|tools| tools.iter().any(|d| d == id))
                {
                    dependents.push(manifest["id"].to_string());
                }
            }
        }
        if !dependents.is_empty() {
            return Err(format!(
                "plugin_in_use: {id} is required by {}. Use --force to override.",
                dependents.join(", ")
            ));
        }
    }
    let (scope, domain) = match kind {
        Kind::Role => (
            roles::ROLE_PLUGIN_TRUST_SCOPE,
            roles::role_plugin_trust_domain(id),
        ),
        Kind::Provider => (
            providers::PROVIDER_PLUGIN_TRUST_SCOPE,
            providers::provider_plugin_trust_domain(id),
        ),
        Kind::Tool => (TOOL_SCOPE, tool_domain(id)),
    };
    let staging = tempfile::tempdir_in(&dir).map_err(error)?;
    let backup = staging.path().join(id);
    fs::rename(&original, &backup).map_err(error)?;
    if let Err(e) = db.delete_trust_domain_blocking(scope.into(), domain) {
        if let Err(restore) = fs::rename(&backup, &original) {
            return Err(format!(
                "{e}, restore failed: {restore}, backup in {}",
                staging.keep().display()
            ));
        }
        return Err(error(e));
    }
    Ok(())
}

/// Single-package installs never grant trust. Distribution installation is a
/// separate offline operation that verifies the full pinned index first.
pub fn manage(
    db: &PersistenceHandle,
    request: nuo_protocol::ControlRequest,
    reload: fn(),
) -> Result<String> {
    use nuo_protocol::ControlRequest::*;
    static MANAGEMENT: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _lock = MANAGEMENT
        .lock()
        .map_err(|_| "plugin management interrupted")?;
    let (kind, summary) = match request {
        QueryPluginInventory => return inventory(db),
        InstallPlugin { source, force } => {
            let dir = Path::new(&source);
            if !dir.is_absolute() {
                return Err("expected absolute source directory".into());
            }
            let mut kinds = Kind::ALL
                .into_iter()
                .filter(|k| dir.join(k.manifest()).is_file());
            let kind = kinds.next().ok_or("missing manifest")?;
            if kinds.next().is_some() {
                return Err("ambiguous plugin package".into());
            }
            let id = dir
                .file_name()
                .and_then(|s| s.to_str())
                .ok_or("invalid source")?;
            let pkg = inspect(dir, kind, id)?;
            let dest = root(kind);
            if dest.join(id).exists() {
                if !force {
                    return Err("already installed, use --force to replace".into());
                }
                check_removal(&dest.join(id), kind, id, force)?;
            }
            pkg.publish(&dest, None)?;
            let admission = pkg.admission(db)?;
            (
                kind,
                format!("Installed {} plugin {id} ({admission}).", kind.as_str()),
            )
        }
        UninstallPlugin { kind, id, force } => {
            uninstall(db, kind, &id, force)?;
            (kind, format!("Uninstalled {} plugin {id}.", kind.as_str()))
        }
        ApprovePlugin { kind, id } => {
            decide(db, kind, &id, true)?;
            (kind, format!("Approved {} plugin {id}.", kind.as_str()))
        }
        RevokePlugin { kind, id } => {
            decide(db, kind, &id, false)?;
            (kind, format!("Revoked {} plugin {id}.", kind.as_str()))
        }
        ReloadPlugins { kind } => (kind, format!("Rescanned {} plugins.", kind.as_str())),
        _ => return Err("invalid plugin request".into()),
    };
    if kind == Kind::Provider {
        reload()
    }
    let inventory: Value = serde_json::from_str(&inventory(db)?).map_err(error)?;
    Ok(json!({"summary":summary,"inventory":inventory}).to_string())
}

#[cfg(test)]
mod ui_tests {
    use super::*;
    #[test]
    fn recommendations_only_bind_provided_tools_and_canonical_identifiers() {
        let mut manifest: Value =
            toml::from_str(include_str!("../../../tests/fixtures/tools/web/tool.toml")).unwrap();
        let specs = tool_ui(&manifest).unwrap();
        assert_eq!(specs.len(), 1);
        assert_eq!(specs["search_web"].extensions["desktop"], "web-desktop");
        let mut unknown = manifest.clone();
        unknown["provides"]["tools"] = json!(["read_url"]);
        assert!(tool_ui(&unknown).is_err());
        for invalid in [
            "web.search",
            "web@1",
            "web.search@0",
            "web.search@01",
            "WEB.search@1",
        ] {
            let mut bad = manifest.clone();
            bad["ui"]["search_web"]["contract"] = json!(invalid);
            assert!(tool_ui(&bad).is_err());
        }
        manifest["ui"]["search_web"]["extensions"]["cli"] = json!("https://example.com/tool");
        assert!(tool_ui(&manifest).is_err());
        assert!(tool_ui(&json!({})).unwrap().is_empty());
    }
}
