//! One immutable distribution, independently admitted runtime packages.
use super::*;
use nuo_protocol::extension_contract::MemberOrigin;
mod link;
use nuo_protocol::extension_contract::{ExtensionContract, ExtensionManifest, ExtensionRevision};
use std::collections::BTreeSet;

fn store() -> PathBuf {
    nuo_host::paths::get().config_dir.join("extensions")
}

fn location(digest: &str) -> Result<PathBuf> {
    if digest.len() != 64
        || !digest
            .bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
    {
        return Err("invalid extension digest".into());
    }
    Ok(store().join(digest))
}

pub(super) fn directory(path: &Path) -> Result<()> {
    if !path.symlink_metadata().map_err(error)?.is_dir() {
        return Err(format!("expected a real directory: {}", path.display()));
    }
    Ok(())
}

pub(super) fn source(dir: &Path) -> Result<Option<(String, ExtensionManifest)>> {
    let path = dir.join("plugin.toml");
    if !path.try_exists().map_err(error)? {
        return Ok(None);
    }
    directory(dir)?;
    let info = path.symlink_metadata().map_err(error)?;
    if !info.is_file() || info.len() > 65536 {
        return Err("invalid plugin.toml".into());
    }
    let raw = fs::read_to_string(path).map_err(error)?;
    #[derive(Deserialize)]
    struct Header {
        schema_version: u32,
    }
    if toml::from_str::<Header>(&raw)
        .map_err(error)?
        .schema_version
        != 2
    {
        return Ok(None);
    }
    let manifest: ExtensionManifest = toml::from_str(&raw).map_err(error)?;
    manifest.validate()?;

    if dir.join("app.toml").try_exists().map_err(error)?
        || Kind::ALL.iter().any(|&kind| has_manifest(dir, kind))
    {
        return Err("ambiguous extension entry point".into());
    }
    Ok(Some((raw, manifest)))
}

fn hash_field(hash: &mut Sha256, bytes: &[u8]) {
    hash.update((bytes.len() as u64).to_be_bytes());
    hash.update(bytes);
}

fn assemble(dir: &Path, out: Option<&Path>) -> Result<ExtensionRevision> {
    assemble_revision(dir, out, true)
}
fn assemble_revision(
    dir: &Path,
    out: Option<&Path>,
    require_compatible: bool,
) -> Result<ExtensionRevision> {
    let (raw, manifest) = source(dir)?.ok_or("expected extension schema 2")?;
    if require_compatible {
        manifest.check_host(env!("CARGO_PKG_VERSION"))?;
    }
    let mut hash = Sha256::new();
    hash.update(b"nuo.extension/2\0");
    hash_field(&mut hash, raw.as_bytes());
    if let Some(out) = out {
        fs::write(out.join("plugin.toml"), raw).map_err(error)?;
    }
    if manifest.metadata.details.icon.is_some() {
        let bytes = crate::metadata::icon(dir)?;
        hash_field(&mut hash, &bytes);
        if let Some(out) = out {
            fs::write(out.join("icon.png"), bytes).map_err(error)?;
        }
    }
    let mut tools = BTreeSet::new();
    let mut agents = BTreeSet::new();
    let mut bindings = std::collections::BTreeMap::new();
    let mut delegation = std::collections::BTreeMap::new();
    let mut permissions = std::collections::BTreeMap::new();
    for (group, ids) in manifest.provides.groups() {
        if ids.is_empty() {
            continue;
        }
        let folder = dir.join(group);
        directory(&folder)?;
        let dest = out.map(|p| p.join(group));
        if let Some(path) = &dest {
            fs::create_dir(path).map_err(error)?;
        }
        for id in ids {
            let child = folder.join(id);
            directory(&child)?;
            let kind = package_kind(&child)?;
            let expected = match group {
                "agents" => Some(Kind::Agent),
                "providers" => Some(Kind::Provider),
                "tools" => Some(Kind::Tool),
                "workflows" => None,
                _ => return Err("unknown member group".into()),
            };
            if kind != expected || (kind.is_none() && source(&child)?.is_some()) {
                return Err(format!("unexpected member kind at {group}/{id}"));
            }
            let (digest, contract) = if let Some(kind) = kind {
                let (pkg, _) = inspect_source(&child, kind, id)?;
                if pkg.isolated() {
                    return Err("isolated tools must be installed as standalone packages".into());
                }
                let contract = pkg.contract()?;
                if let Some(dest) = &dest {
                    pkg.publish(dest, None)?;
                }
                (pkg.digest, contract)
            } else {
                let (_, revision) = crate::app::stage_workflow(&child, dest.as_deref(), Some(id))?;
                (revision.digest, revision.contract)
            };
            hash_field(&mut hash, group.as_bytes());
            hash_field(&mut hash, id.as_bytes());
            hash_field(&mut hash, digest.as_bytes());
            tools.extend(contract.dependencies.tools);
            agents.extend(contract.dependencies.agents);
            bindings.extend(contract.bindings);
            delegation.extend(contract.delegation);
            permissions.extend(contract.permissions);
        }
    }
    tools.retain(|id| !manifest.provides.tools.contains(id));
    agents.retain(|id| !manifest.provides.agents.contains(id));
    if tools != manifest.dependencies.tools.iter().cloned().collect()
        || agents != manifest.dependencies.agents.iter().cloned().collect()
    {
        return Err(format!(
            "external dependencies must match members: tools={tools:?}, agents={agents:?}"
        ));
    }
    Ok(ExtensionRevision {
        digest: hex::encode(hash.finalize()),
        metadata: manifest.metadata,
        contract: ExtensionContract {
            provides: manifest.provides,
            bindings,
            delegation,
            requires_host: manifest.requires_host,
            dependencies: manifest.dependencies,
            permissions,
        },
    })
}

fn publish(dir: &Path, out: &Path, install: bool) -> Result<ExtensionRevision> {
    fs::create_dir_all(out).map_err(error)?;
    let stage = tempfile::tempdir_in(out).map_err(error)?;
    let revision = assemble(dir, Some(stage.path()))?;
    if assemble(stage.path(), None)? != revision {
        return Err("extension changed during staging".into());
    }
    let dest = out.join(if install {
        &revision.digest
    } else {
        &revision.metadata.id
    });
    if dest.try_exists().map_err(error)? {
        if install && assemble(&dest, None)? == revision {
            return Ok(revision);
        }
        return Err("destination exists or revision changed".into());
    }
    fs::rename(stage.path(), dest).map_err(error)?;
    Ok(revision)
}

pub(super) fn pack(dir: &Path, out: Option<&Path>) -> Result<String> {
    let r = match out {
        Some(out) => publish(dir, out, false)?,
        None => assemble(dir, None)?,
    };
    let mut report = json!(r);
    report["id"] = json!(r.metadata.id);
    report["kind"] = json!("extension");
    Ok(report.to_string())
}

pub(super) fn install(dir: &Path) -> Result<String> {
    let revision = publish(dir, &store(), true)?;
    Ok(format!(
        "Staged {} at {}. Activate members separately.",
        revision.metadata.id, revision.digest
    ))
}

pub(super) fn inventory() -> Result<Vec<ExtensionRevision>> {
    let mut entries = Vec::new();
    if !store().try_exists().map_err(error)? {
        return Ok(entries);
    }
    for entry in fs::read_dir(store()).map_err(error)? {
        let path = entry.map_err(error)?.path();
        let Some(digest) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if location(digest).is_err() {
            continue;
        }
        match assemble_revision(&path, None, false) {
            Ok(revision) if revision.digest == digest => entries.push(revision),
            _ => tracing::warn!(%digest,"skipping changed extension revision"),
        }
    }
    entries.sort_by(|a, b| (&a.metadata.id, &a.digest).cmp(&(&b.metadata.id, &b.digest)));
    Ok(entries)
}

// Only copies of verified, declared assets may enter the normal installer.
pub(super) fn member(
    digest: &str,
    group: &str,
    id: &str,
) -> Result<(tempfile::TempDir, PathBuf, MemberOrigin)> {
    let temp = tempfile::tempdir().map_err(error)?;
    let revision = assemble(&location(digest)?, Some(temp.path()))?;
    if revision.digest != digest
        || !revision
            .contract
            .provides
            .groups()
            .into_iter()
            .any(|(g, ids)| g == group && ids.iter().any(|i| i == id))
    {
        return Err("changed revision or undeclared member".into());
    }
    let path = temp.path().join(group).join(id);
    let owner = MemberOrigin {
        extension: revision.metadata.id,
        revision: digest.into(),
        member: id.into(),
    };
    let linked = link::prepare(&path, group, &owner, &revision.contract)?;
    Ok((temp, linked, owner))
}

pub(super) fn remove(digest: &str) -> Result<bool> {
    let dir = location(digest)?;
    if !dir.try_exists().map_err(error)? {
        return Ok(false);
    }
    let temp = tempfile::tempdir_in(store()).map_err(error)?;
    if assemble_revision(&dir, Some(temp.path()), false)?.digest != digest {
        return Err("refusing to remove changed revision".into());
    }
    compare_tree(&dir, temp.path())?;
    let retired = temp.path().join("retired");
    fs::rename(dir, retired).map_err(error)?;
    temp.close().map_err(error)?;
    Ok(true)
}

fn compare_tree(src: &Path, expected: &Path) -> Result<()> {
    for entry in fs::read_dir(src).map_err(error)? {
        let entry = entry.map_err(error)?;
        let target = expected.join(entry.file_name());
        let kind = entry.file_type().map_err(error)?;
        if kind.is_dir() && target.is_dir() {
            compare_tree(&entry.path(), &target)?;
        } else if !kind.is_file()
            || !target.is_file()
            || (entry.file_name() == "package.sha256"
                && fs::read(entry.path()).map_err(error)? != fs::read(target).map_err(error)?)
        {
            return Err("unexpected asset in extension revision".into());
        }
    }
    Ok(())
}

// Keep ordinary installers from taking a pinned ID after explicit removal.
pub(super) fn standalone_id(id: &str) -> Result<()> {
    if id.starts_with("nx-")
        && id.rsplit_once('-').is_some_and(|(_, hash)| {
            hash.len() == 32 && hash.bytes().all(|b| b.is_ascii_hexdigit())
        })
    {
        return Err("reserved extension member ID".into());
    }
    Ok(())
}
pub(super) const MARKER: &str = ".nuo-origin.json";

pub(super) fn origin(pkg: &Package) -> Result<Option<MemberOrigin>> {
    let file = pkg.dir.join(MARKER);
    if !file.try_exists().map_err(error)? {
        return Ok(None);
    }
    let meta = file.symlink_metadata().map_err(error)?;
    if !meta.is_file() || meta.len() > 4096 {
        return Err("invalid origin record".into());
    }
    let (owner, digest): (MemberOrigin, String) =
        serde_json::from_slice(&fs::read(file).map_err(error)?).map_err(error)?;
    if !owner.valid() || owner.runtime_id() != pkg.id || digest != pkg.digest {
        return Err(format!("changed member {}", pkg.id));
    }
    Ok(Some(owner))
}
