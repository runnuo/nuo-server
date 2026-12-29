//! Package validation, digest-bound admission, staged installation and inventory.
pub mod doctor;
mod extension;
mod isolated;
pub use isolated::stage_isolated;
pub mod verify;
use crate::{provider_plugins as providers, roles};
use nuo_persistence::db::PersistenceHandle;
use nuo_protocol::extension::{ExtensionDetails, ExtensionMetadata};
use nuo_protocol::extension_contract::ExtensionContract;
use nuo_protocol::{
    PluginAdmission, PluginConfigSchema, PluginInventoryEntry, PluginKind as Kind,
    agent_manifest::validate_relative_asset_path, is_valid_agent_definition_id,
};
use nuo_trust::{Admission, TrustEffect};
use serde::Deserialize;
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
    let folder = match kind {
        Kind::Agent => "roles",
        Kind::Provider => "providers",
        Kind::Tool => "tools",
    };
    nuo_host::paths::get().config_dir.join(folder)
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
fn manifest_name(dir: &Path, kind: Kind) -> Result<&'static str> {
    if kind == Kind::Agent {
        roles::manifest_name(dir).map_err(error)
    } else {
        Ok(kind.manifest())
    }
}
fn has_manifest(dir: &Path, kind: Kind) -> bool {
    if kind == Kind::Agent {
        roles::has_manifest(dir)
    } else {
        dir.join(kind.manifest()).is_file()
    }
}

/// Checks, packing and installation must agree on the single entry point.
fn package_kind(dir: &Path) -> Result<Option<Kind>> {
    let mut kinds = Kind::ALL.into_iter().filter(|k| has_manifest(dir, *k));
    let first = kinds.next();
    let bundle = dir.join("plugin.toml").try_exists().map_err(error)?;
    if kinds.next().is_some() || (bundle && first.is_some()) {
        return Err("ambiguous plugin package".into());
    }
    if !bundle && first.is_none() {
        return Err("missing manifest".into());
    }
    Ok(first)
}

fn read_source_manifest(dir: &Path, kind: Kind) -> Result<(PathBuf, String, Value)> {
    if dir.is_symlink() {
        return Err("refusing symlinked package directory".into());
    }
    let dir = dir.canonicalize().map_err(error)?;
    let path = asset(&dir, manifest_name(&dir, kind)?)?;
    if path.metadata().map_err(error)?.len() > 262144 {
        return Err("oversized manifest".into());
    }
    let raw = fs::read_to_string(path).map_err(error)?;
    let m: Value = toml::from_str(&raw).map_err(error)?;
    Ok((dir, raw, m))
}

fn read_manifest(dir: &Path, kind: Kind, id: &str) -> Result<(PathBuf, String, Value)> {
    if !is_valid_agent_definition_id(id) {
        return Err(format!("invalid package {id}"));
    }
    let (dir, raw, m) = read_source_manifest(dir, kind)?;
    if m["id"] != id {
        return Err(format!("manifest ID differs from {id}"));
    }
    Ok((dir, raw, m))
}

fn tool_names(m: &Value) -> Result<&[Value]> {
    if m["runtime"] == nuo_protocol::plugin::isolated::RUNTIME {
        nuo_protocol::plugin::isolated::validate(m)?;
    } else if m["runtime"] != "stdio" || m["schema_version"] != 1 {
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
    Ok(names)
}

/// Index source manifests without requiring a compiled executable or a
/// running daemon. This is discovery only and never confers admission.
pub fn tools(dir: &Path, capability: Option<&str>) -> Result<String> {
    let mut catalog = std::collections::BTreeMap::new();
    for entry in fs::read_dir(dir).map_err(error)? {
        let entry = entry.map_err(error)?;
        let path = entry.path();
        if !entry.file_type().map_err(error)?.is_dir() {
            continue;
        }
        let mut sources = Vec::new();
        if let Some((_, manifest)) = extension::source(&path)? {
            for id in manifest.provides.tools {
                let folder = path.join("tools");
                extension::directory(&folder)?;
                sources.push((folder.join(&id), Some((manifest.metadata.id.clone(), id))));
            }
        } else if has_manifest(&path, Kind::Tool) {
            sources.push((path, None));
        }
        for (path, expected) in sources {
            // A checkout may be named nuo-ext-web, web, or a local alias.
            // Installed packages still have to match the expected directory ID.
            let (_, _, m) = read_source_manifest(&path, Kind::Tool)?;
            let id = m["id"]
                .as_str()
                .filter(|id| is_valid_agent_definition_id(id))
                .ok_or_else(|| format!("invalid tool package ID in {}", path.display()))?;
            if expected
                .as_ref()
                .is_some_and(|(_, expected)| expected != id)
            {
                return Err("tool member ID mismatch".into());
            }
            let names = tool_names(&m)?;
            let metadata = ExtensionMetadata::deserialize(&m).map_err(error)?;
            metadata.validate()?;
            let mut record = json!(metadata);
            record["tools"] = json!(names);
            record["permissions"] = m["permissions"].clone();
            let key = expected.map_or_else(
                || id.to_owned(),
                |(extension, _)| format!("{extension}/tools/{id}"),
            );
            if catalog.insert(key, record).is_some() {
                return Err(format!("duplicate tool package ID '{id}'"));
            }
        }
    }
    if let Some(name) = capability {
        catalog.retain(|_, m| {
            m["tools"]
                .as_array()
                .is_some_and(|names| names.iter().any(|n| n == name))
        });
    }
    serde_json::to_string_pretty(&catalog).map_err(error)
}

pub fn inspect(dir: &Path, kind: Kind, id: &str) -> Result<Package> {
    let (dir, raw, m) = read_manifest(dir, kind, id)?;
    let mut files = vec![manifest_name(&dir, kind)?.to_owned()];
    let details = ExtensionDetails::deserialize(&m).map_err(error)?;
    details.validate()?;
    if details.icon.is_some() {
        files.push("icon.png".into());
    }
    let mut ui = Default::default();
    let digest = match kind {
        Kind::Provider => {
            let plugin = providers::load_plugin_package(&dir, id)?;
            if let Some(w) = plugin.manifest.wasm {
                files.push(w.module)
            }
            plugin.content_digest
        }
        Kind::Agent => {
            let plugin = roles::load_plugin_package(&dir, id)?;
            if let Some(p) = plugin.manifest.prompt_file.as_deref() {
                files.push(p.to_owned())
            }
            plugin.content_digest
        }
        Kind::Tool => {
            tool_names(&m)?;
            if m["command"].as_array().is_none_or(|cmd| cmd.len() != 1) {
                return Err("expected exactly one relative executable path".into());
            }
            let rel = m["command"][0].as_str().ok_or("missing tool command")?;
            if !rel.starts_with("bin/") || rel[4..].contains('/') {
                return Err("expected an executable directly under bin/".into());
            }
            if m["runtime"] == nuo_protocol::plugin::isolated::RUNTIME {
                isolated::check_files(&dir, rel)?;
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
            if details.icon.is_some() {
                crate::metadata::hash_icon(&mut hash, &dir)?;
            }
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
    if !is_valid_agent_definition_id(id) {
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
        .filter(|id| is_valid_agent_definition_id(id))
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
    /// Validate the installed member marker against the inspected bytes.
    pub fn origin(&self) -> Result<Option<nuo_protocol::extension_contract::MemberOrigin>> {
        extension::origin(self)
    }

    pub fn check_binding(
        &self,
        name: &str,
        binding: &nuo_protocol::extension_contract::ToolBinding,
        delegation: Option<&nuo_protocol::agent_manifest::AgentDelegation>,
    ) -> Result<()> {
        let version = self.manifest["version"].as_str();
        if !binding.matches(&binding.package, version) {
            return Err(format!(
                "{} does not satisfy {name}: requires {}, found {}",
                binding.package,
                binding.version.as_deref().unwrap_or("*"),
                version.unwrap_or("unknown")
            ));
        }
        if !tool_names(&self.manifest)?.iter().any(|n| n == name) {
            return Err(format!("{} does not export {name}", binding.package));
        }
        if delegation.is_some_and(|d| d.tools.iter().any(|tool| tool == name))
            && !nuo_tool_sdk::plugin_protocol::allows_delegated_read_permissions(
                &self.manifest["permissions"],
            )
        {
            return Err(format!(
                "package '{}' cannot delegate '{name}': require confined = true, known boolean permissions and no exec or fs_write",
                binding.package
            ));
        }
        Ok(())
    }
    fn contract(&self) -> Result<ExtensionContract> {
        let mut contract = ExtensionContract::default();
        match self.kind {
            Kind::Agent => {
                contract.provides.agents.push(self.id.clone());
                if let Some(request) = self.manifest.get("delegation") {
                    contract.delegation.insert(
                        format!("agents/{}", self.id),
                        nuo_protocol::agent_manifest::AgentDelegation::deserialize(request)
                            .map_err(error)?,
                    );
                }
                if let Some(bindings) = self.manifest.get("bindings") {
                    contract.bindings.insert(
                        format!("agents/{}", self.id),
                        nuo_protocol::extension_contract::Bindings::deserialize(bindings)
                            .map_err(error)?,
                    );
                }
                if let Some(tools) = self.manifest["dependencies"].get("tools") {
                    contract.dependencies.tools =
                        Vec::<String>::deserialize(tools).map_err(error)?;
                }
            }
            Kind::Tool => contract.provides.tools.push(self.id.clone()),
            Kind::Provider => contract.provides.providers.push(self.id.clone()),
        }
        if let Some(permissions) = self.manifest.get("permissions") {
            contract.permissions.insert(
                format!("{}s/{}", self.kind.as_str(), self.id),
                permissions.clone(),
            );
        }
        Ok(contract)
    }
    pub fn admission(&self, db: &PersistenceHandle) -> Result<PluginAdmission> {
        let admission = match self.kind {
            Kind::Provider => providers::check_provider_plugin_admission(
                db,
                &providers::load_plugin_package(&self.dir, &self.id)?,
                now(),
            ),
            Kind::Agent => roles::check_role_plugin_admission(
                db,
                &roles::load_plugin_package(&self.dir, &self.id)?,
                now(),
            ),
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
            }
        };
        Ok(match admission {
            Admission::NotRequired => PluginAdmission::NotRequired,
            Admission::Trusted => PluginAdmission::Trusted,
            Admission::Pending => PluginAdmission::Pending,
            Admission::Changed => PluginAdmission::DigestChanged,
            Admission::Denied => PluginAdmission::Revoked,
            Admission::Expired => PluginAdmission::Expired,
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
            Kind::Agent => {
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
        self.publish_member(dest, db, None)
    }
    fn publish_member(
        &self,
        dest: &Path,
        db: Option<&PersistenceHandle>,
        origin: Option<&nuo_protocol::extension_contract::MemberOrigin>,
    ) -> Result<()> {
        fs::create_dir_all(dest).map_err(error)?;
        let stage = isolated::private_dir(dest)?;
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
                    fs::Permissions::from_mode(
                        if self.kind == Kind::Tool && rel.starts_with("bin/") {
                            0o755
                        } else {
                            0o644
                        },
                    ),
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
        if target.join(extension::MARKER).try_exists().map_err(error)? {
            return Err("cannot replace a managed member in place".into());
        }
        if let Some(owner) = origin {
            fs::write(
                next.join(extension::MARKER),
                serde_json::to_vec(&(owner, &self.digest)).map_err(error)?,
            )
            .map_err(error)?;
        }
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
                // Distribution updates cannot clear an explicit denial, even
                // when a replacement adds elevated permissions or WASM.
                let auto_approve = match self.kind {
                    Kind::Provider => {
                        let plugin = providers::load_plugin_package(&target, &self.id)?;
                        plugin.requires_admission()
                            && !providers::provider_plugin_revoked(db, &plugin)?
                    }
                    Kind::Agent => {
                        let plugin = roles::load_plugin_package(&target, &self.id)?;
                        plugin.requires_admission() && !roles::role_plugin_revoked(db, &plugin)?
                    }
                    Kind::Tool => true,
                };
                if auto_approve {
                    installed.decide(db, true)?
                }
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

// Require publisher metadata on incoming packages, without changing the
// runtime defaults used when opening previously installed packages.
fn inspect_source(dir: &Path, kind: Kind, id: &str) -> Result<(Package, ExtensionMetadata)> {
    let package = inspect(dir, kind, id)?;
    let metadata = ExtensionMetadata::deserialize(&package.manifest).map_err(error)?;
    metadata.validate()?;
    Ok((package, metadata))
}

pub fn install(db: &PersistenceHandle, kind: Kind, src: &Path) -> Result<()> {
    let index: Index =
        toml::from_str(&fs::read_to_string(src.join("distributions.toml")).map_err(error)?)
            .map_err(error)?;
    let mut seen = std::collections::HashSet::new();
    let mut verified = Vec::new();
    for pin in index.package {
        extension::standalone_id(&pin.id)?;
        let (pkg, _) = inspect_source(&src.join(&pin.id), kind, &pin.id)?;
        if kind == Kind::Tool {
            isolated::check_distribution(&pkg, &root(kind).join(&pin.id))?;
        }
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
    let Some(kind) = package_kind(src)? else {
        if extension::source(src)?.is_some() {
            return extension::pack(src, out);
        }
        return crate::app::pack(src, out);
    };
    // Source checkouts may have a repository name or be addressed as ".".
    // The published directory and manifest must still agree.
    let (_, _, manifest) = read_source_manifest(src, kind)?;
    let id = manifest["id"].as_str().ok_or("missing package ID")?;
    let (p, metadata) = inspect_source(src, kind, id)?;
    extension::standalone_id(id)?;
    if let Some(out) = out {
        if out.join(id).try_exists().map_err(error)? {
            return Err(format!("destination exists: {}", out.join(id).display()));
        }
        p.publish(out, None)?
    }
    let mut report = json!(p.contract()?);
    report["id"] = json!(id);
    report["kind"] = json!(kind);
    report["digest"] = json!(p.digest);
    report["metadata"] = json!(metadata);
    Ok(report.to_string())
}
pub fn decide(db: &PersistenceHandle, kind: Kind, id: &str, allow: bool) -> Result<String> {
    let p = match inspect(&root(kind).join(id), kind, id) {
        Ok(package) => package,
        // A damaged or missing executable must never strand a live grant.
        // Deny the previously recorded digest even if the bytes are restored.
        Err(reason) if !allow && kind == Kind::Tool && is_valid_agent_definition_id(id) => {
            let domain = tool_domain(id);
            let stored = db
                .load_workspace_trust_grants_blocking(TOOL_SCOPE)
                .map_err(error)?
                .into_iter()
                .find(|g| g.domain == domain)
                .ok_or(reason)?;
            db.upsert_workspace_trust_grant_blocking(
                TOOL_SCOPE.into(),
                domain,
                TrustEffect::Denied,
                stored.digest.clone(),
                0,
            )
            .map_err(error)?;
            return Ok(json!({"kind":kind,"id":id,"admission":PluginAdmission::Revoked,"digest":stored.digest}).to_string());
        }
        Err(reason) => return Err(reason),
    };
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
                .filter(|s| is_valid_agent_definition_id(s))
            else {
                continue;
            };
            if !has_manifest(&path, kind) {
                continue;
            }
            let (p, origin) = match inspect(&path, kind, id).and_then(|p| {
                let owner = extension::origin(&p)?;
                Ok((p, owner))
            }) {
                Ok(item) => item,
                Err(e) => {
                    entries.push(json!({"id":id,"kind":kind,"admission":"invalid","error":e}));
                    continue;
                }
            };
            let m = &p.manifest;
            let runtime = match kind {
                Kind::Tool if p.isolated() => nuo_protocol::plugin::isolated::RUNTIME,
                Kind::Tool => "stdio",
                Kind::Agent => "data",
                Kind::Provider if m["wasm"].is_object() => "wasm",
                _ => "declarative",
            };
            let details = match kind {
                Kind::Provider => m["root_url"].clone(),
                Kind::Agent => m["dependencies"]["tools"].clone(),
                Kind::Tool => m["provides"]["tools"].clone(),
            };
            let reload_pending = kind == Kind::Provider
                && providers::ProviderPluginRegistry::load_one(id)
                    .is_none_or(|live| live.content_digest != p.digest);
            let row = PluginInventoryEntry {
                origin,
                contract: p.contract()?,
                id: id.to_owned(),
                kind,
                metadata: ExtensionDetails::deserialize(m).map_err(error)?,
                schema_version: m["schema_version"]
                    .as_u64()
                    .and_then(|v| u32::try_from(v).ok()),
                name: m["name"].as_str().unwrap_or(id).to_owned(),
                version: m["version"].as_str().map(str::to_owned),
                description: m["description"].as_str().map(str::to_owned),
                runtime: runtime.to_owned(),
                admission: p.admission(db)?,
                digest: Some(p.digest),
                path: Some(path.to_string_lossy().into_owned()),
                details: vec![details.to_string()],
                reload_pending,
                error: None,
            };
            entries.push(json!(row))
        }
    }
    entries.sort_by_key(|e| (e["kind"].to_string(), e["id"].to_string()));
    Ok(json!({"entries":entries,"bundles":crate::app::inventory()?,"extensions":extension::inventory()?}).to_string())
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
        if source.admission(db)? != PluginAdmission::Trusted {
            return Err(format!("untrusted tool {id}"));
        }
        let cache = nuo_host::paths::get().cache_dir;
        let temp = isolated::execution_snapshot(&cache, &source)
            .map_err(|reason| format!("cannot stage tool {id} in {}: {reason}", cache.display()))?;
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
        if p.digest != self.package.digest || p.admission(&self.db)? != PluginAdmission::Trusted {
            return Err("tool admission expired, revoked or changed".into());
        }
        Ok(())
    }
}

/// Verify that replacing an installed `Tool` package with `new_pkg` will not
/// break any installed `Agent`'s `[bindings.tools]` SemVer range or remove a
/// tool export that an installed dependent `Agent` relies on.
fn check_tool_upgrade_compatibility(existing_dir: &Path, new_pkg: &Package) -> Result<()> {
    let old = inspect(existing_dir, Kind::Tool, &new_pkg.id)?;
    isolated::check_replacement(&old, new_pkg)?;
    let old_exports: std::collections::BTreeSet<String> = tool_names(&old.manifest)?
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    let new_exports: std::collections::BTreeSet<String> = tool_names(&new_pkg.manifest)?
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    let removed_exports: std::collections::BTreeSet<&str> = old_exports
        .difference(&new_exports)
        .map(String::as_str)
        .collect();

    let agents_root = root(Kind::Agent);
    if !agents_root.try_exists().map_err(error)? {
        return Ok(());
    }
    let entries = fs::read_dir(&agents_root).map_err(error)?;

    let mut conflicts = Vec::new();
    for entry in entries {
        let entry = entry.map_err(error)?;
        let path = entry.path();
        if !entry.file_type().map_err(error)?.is_dir() {
            continue;
        }
        let Some(agent_id) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !is_valid_agent_definition_id(agent_id)
            || !(path.join("agent.toml").try_exists().map_err(error)?
                || path.join("role.toml").try_exists().map_err(error)?)
        {
            continue;
        }
        let agent = inspect(&path, Kind::Agent, agent_id);
        let (contract, agent_pkg) = match agent.and_then(|pkg| Ok((pkg.contract()?, pkg))) {
            Ok(checked) => checked,
            Err(_) if !new_pkg.isolated() => continue,
            Err(_) => return Err(format!("cannot verify dependencies of agent '{agent_id}'")),
        };
        let mut bound_to_other = std::collections::HashSet::new();
        for (member, selection) in &contract.bindings {
            for (tool_name, binding) in &selection.tools {
                if binding.package == new_pkg.id {
                    if let Err(reason) =
                        new_pkg.check_binding(tool_name, binding, contract.delegation.get(member))
                    {
                        conflicts.push(format!(
                            "agent '{agent_id}' binding '{tool_name}': {reason}"
                        ));
                    }
                } else {
                    bound_to_other.insert(tool_name.clone());
                }
            }
        }
        if !removed_exports.is_empty()
            && contract
                .dependencies
                .tools
                .iter()
                .any(|dep| dep == &new_pkg.id)
            && let Some(cap_tools) = agent_pkg.manifest["capabilities"]["tools"].as_array()
        {
            for tool_name in cap_tools.iter().filter_map(Value::as_str) {
                if removed_exports.contains(tool_name) && !bound_to_other.contains(tool_name) {
                    conflicts.push(format!(
                        "agent '{agent_id}' depends on '{}' and requires removed tool '{tool_name}'",
                        new_pkg.id
                    ));
                }
            }
        }
    }

    if !conflicts.is_empty() {
        return Err(format!(
            "refusing incompatible upgrade of tool '{}' (v{}): {}",
            new_pkg.id,
            new_pkg.manifest["version"].as_str().unwrap_or("unknown"),
            conflicts.join("; ")
        ));
    }
    Ok(())
}

/// A retired role cannot pass admission inspection. Its bounded manifest
/// still identifies the installed directory for an explicit removal or
/// replacement. Never use this check on the incoming package or for grants.
fn check_removal(dir: &Path, kind: Kind, id: &str, force: bool) -> Result<()> {
    if force && kind == Kind::Agent {
        let (_, _, manifest) = read_manifest(dir, kind, id)?;
        if let Some(version) = manifest["schema_version"].as_u64()
            && (1..u64::from(nuo_protocol::AGENT_DEFINITION_SCHEMA_VERSION)).contains(&version)
        {
            return Ok(());
        }
    }
    inspect(dir, kind, id).map(|_| ())
}

fn uninstall(db: &PersistenceHandle, kind: Kind, id: &str, force: bool) -> Result<()> {
    let dir = root(kind);
    let original = dir.join(id);
    if force && kind == Kind::Tool {
        // A damaged or unsupported image can still be removed by its owner.
        // Do not reuse this exception for replacement, inspection or approval.
        read_manifest(&original, kind, id)?;
    } else {
        check_removal(&original, kind, id, force)?;
    }
    if kind == Kind::Agent
        && !force
        && crate::app::inventory()?
            .iter()
            .any(|r| r.contract.dependencies.agents.iter().any(|a| a == id))
    {
        return Err(format!("plugin_in_use: installed workflow requires {id}"));
    }
    if kind == Kind::Tool && !force {
        let mut dependents = Vec::new();
        let roles = root(Kind::Agent);
        if roles.exists() {
            for entry in fs::read_dir(roles).map_err(error)? {
                let path = entry.map_err(error)?.path();
                if !roles::has_manifest(&path) {
                    continue;
                }
                let manifest: Value = toml::from_str(
                    &fs::read_to_string(path.join(manifest_name(&path, Kind::Agent)?))
                        .map_err(error)?,
                )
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
        Kind::Agent => (
            roles::ROLE_PLUGIN_TRUST_SCOPE,
            roles::role_plugin_trust_domain(id),
        ),
        Kind::Provider => (
            providers::PROVIDER_PLUGIN_TRUST_SCOPE,
            providers::provider_plugin_trust_domain(id),
        ),
        Kind::Tool => (TOOL_SCOPE, tool_domain(id)),
    };
    let staging = isolated::private_dir(&dir)?;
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
    let report = |summary: String| -> Result<String> {
        let inventory: Value = serde_json::from_str(&inventory(db)?).map_err(error)?;
        Ok(json!({"summary":summary,"inventory":inventory}).to_string())
    };
    let _verified;
    let mut origin = None;
    let request = if let ActivateExtensionMember { digest, group, id } = request {
        let (snapshot, path, owner) = extension::member(&digest, &group, &id)?;
        origin = Some(owner);
        _verified = snapshot;
        InstallPlugin {
            source: path.to_str().ok_or("invalid member path")?.to_owned(),
            force: false,
        }
    } else {
        request
    };
    let (kind, summary) = match request {
        RemovePluginRevision { digest } => {
            if extension::remove(&digest)? {
                return report(format!(
                    "Removed distribution {digest}. Activated members remain installed."
                ));
            }
            crate::app::revision(&digest)?;
            crate::app::command("uninstall", &digest)?;
            return report(format!("Removed plugin revision {digest}."));
        }
        QueryPluginInventory => return inventory(db),
        ApplyReviewedPlugin {
            kind,
            id,
            digest,
            source,
            previous_digest,
            previous_admission,
        } => {
            if !is_valid_agent_definition_id(&id) {
                return Err("invalid plugin id".into());
            }
            extension::standalone_id(&id)?;
            let dest = root(kind);
            let path = dest.join(&id);
            let old = path
                .try_exists()
                .map_err(error)?
                .then(|| inspect(&path, kind, &id))
                .transpose()?;
            if old.as_ref().map(|p| &p.digest) != previous_digest.as_ref()
                || old.as_ref().map(|p| p.admission(db)).transpose()? != previous_admission
                || matches!(
                    previous_admission,
                    Some(
                        PluginAdmission::Invalid
                            | PluginAdmission::Expired
                            | PluginAdmission::Revoked
                    )
                )
                || old
                    .as_ref()
                    .map(extension::origin)
                    .transpose()?
                    .flatten()
                    .is_some()
            {
                return Err("installed package changed or cannot be replaced".into());
            }
            if let Some(source) = source {
                let dir = Path::new(&source);
                if !dir.is_absolute()
                    || dir.file_name().and_then(|s| s.to_str()) != Some(&id)
                    || package_kind(dir)? != Some(kind)
                {
                    return Err("invalid reviewed source".into());
                }
                let (pkg, _) = inspect_source(dir, kind, &id)?;
                if pkg.digest != digest {
                    return Err("reviewed source changed".into());
                }
                if old.is_some() {
                    check_removal(&path, kind, &id, true)?;
                    if kind == Kind::Tool {
                        check_tool_upgrade_compatibility(&path, &pkg)?;
                    }
                }
                pkg.publish_member(&dest, Some(db), None)?;
            } else {
                let pkg = old.ok_or("missing reviewed package")?;
                if pkg.digest != digest {
                    return Err("reviewed digest changed".into());
                }
                pkg.decide(db, true)?;
            }
            (
                kind,
                format!("Applied reviewed {} plugin {id}.", kind.as_str()),
            )
        }
        InstallPlugin { source, force } => {
            let dir = Path::new(&source);
            if !dir.is_absolute() {
                return Err("expected absolute source directory".into());
            }
            let Some(kind) = package_kind(dir)? else {
                if force {
                    return Err("unnecessary --force for immutable revision".into());
                }
                if extension::source(dir)?.is_some() {
                    return report(extension::install(dir)?);
                }
                let result = crate::app::command_with_origin("install", &source, origin.as_ref())?;
                return report(format!(
                    "Staged {} at {}. No permissions granted.",
                    result["manifest"]["id"].as_str().unwrap_or_default(),
                    result["sha256"].as_str().unwrap_or_default()
                ));
            };
            let id = dir
                .file_name()
                .and_then(|s| s.to_str())
                .ok_or("invalid source")?;
            if origin.is_none() {
                extension::standalone_id(id)?;
            }
            let (pkg, _) = inspect_source(dir, kind, id)?;
            let dest = root(kind);
            if dest.join(id).exists() {
                if !force {
                    return Err("already installed, use --force to replace".into());
                }
                check_removal(&dest.join(id), kind, id, force)?;
                if kind == Kind::Tool {
                    check_tool_upgrade_compatibility(&dest.join(id), &pkg)?;
                }
            }
            pkg.publish_member(&dest, None, origin.as_ref())?;
            let admission = pkg.admission(db)?.as_str();
            let runtime = if pkg.isolated() {
                "isolated-stdio, "
            } else {
                ""
            };
            (
                kind,
                format!(
                    "Installed {} plugin {id} ({runtime}{admission}).",
                    kind.as_str()
                ),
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
    report(summary)
}

#[cfg(test)]
mod ui_tests {
    use super::*;
    #[test]
    fn source_catalog_uses_manifest_identity_without_relaxing_package_checks() {
        let root = tempfile::tempdir().unwrap();
        let repo = root.path().join("nuo-ext-web");
        fs::create_dir(&repo).unwrap();
        let spec = include_str!("../../../tests/fixtures/tools/web/tool.toml");
        fs::write(repo.join("tool.toml"), spec).unwrap();
        let catalog: Value =
            serde_json::from_str(&tools(root.path(), Some("read_url")).unwrap()).unwrap();
        assert_eq!(catalog["web"]["name"], "Web Search & Page Reader");
        assert!(catalog.get("nuo-ext-web").is_none());
        assert!(read_manifest(&repo, Kind::Tool, "nuo-ext-web").is_err());
        let alias = root.path().join("web");
        fs::create_dir(&alias).unwrap();
        fs::write(alias.join("tool.toml"), spec).unwrap();
        assert!(
            tools(root.path(), None)
                .unwrap_err()
                .contains("duplicate tool package ID")
        );
        fs::write(
            alias.join("tool.toml"),
            spec.replace("id = \"web\"", "id = \"../bad\""),
        )
        .unwrap();
        assert!(
            tools(root.path(), None)
                .unwrap_err()
                .contains("invalid tool package ID")
        );
    }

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
