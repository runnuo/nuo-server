//! An owner's explicit isolation requirement cannot be weakened by the source
//! package, a forced upgrade, or an automatically trusted distribution.
use super::*;
use nuo_protocol::plugin::isolated as policy;

impl Package {
    pub fn isolated(&self) -> bool {
        self.kind == Kind::Tool && self.manifest["runtime"] == policy::RUNTIME
    }
}

/// Both the installer and execution snapshots must be private at creation,
/// including on systems with a group-writable umask.
pub(super) fn private_dir(parent: &Path) -> Result<tempfile::TempDir> {
    let mut builder = tempfile::Builder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    builder.prefix(".nuo-").tempdir_in(parent).map_err(error)
}

/// Live tools keep a private copy for the lifetime of the broker. Resolve
/// ancestor aliases (including Desktop's short socket path) before comparing
/// canonical assets with their root. Reject redirects at the cache itself.
pub(super) fn execution_snapshot(cache: &Path, source: &Package) -> Result<tempfile::TempDir> {
    fs::create_dir_all(cache).map_err(error)?;
    extension::directory(cache)?;
    let temp = private_dir(&cache.canonicalize().map_err(error)?)?;
    source.publish(temp.path(), None)?;
    Ok(temp)
}

/// Snapshot only the two reviewed files into an owner-private temporary root.
/// The daemon receives this directory through ordinary owner IPC and inspects
/// it again. Never send the mutable publisher directory after checking it.
pub fn stage_isolated(src: &Path) -> Result<(tempfile::TempDir, PathBuf)> {
    extension::directory(src)?;
    if package_kind(src)? != Some(Kind::Tool) {
        return Err("expected a standalone isolated-stdio tool".into());
    }
    regular(&src.join("tool.toml"))?;
    let (_, _, manifest) = read_source_manifest(src, Kind::Tool)?;
    policy::validate(&manifest)?;
    let id = manifest["id"].as_str().ok_or("missing isolated tool ID")?;
    extension::standalone_id(id)?;
    let (pkg, _) = inspect_source(src, Kind::Tool, id)?;
    if !pkg.isolated() || pkg.manifest != manifest {
        return Err("isolated tool manifest changed during inspection".into());
    }
    let staging = private_dir(&std::env::temp_dir())?;
    pkg.publish(staging.path(), None)?;
    let target = staging.path().join(id);
    Ok((staging, target))
}

fn regular(path: &Path) -> Result<()> {
    if path.symlink_metadata().map_err(error)?.is_file() {
        Ok(())
    } else {
        Err("isolated tools require regular files without symlinks".into())
    }
}

pub(super) fn check_files(dir: &Path, rel: &str) -> Result<()> {
    regular(&dir.join("tool.toml"))?;
    extension::directory(&dir.join("bin"))?;
    let exe = dir.join(rel);
    regular(&exe)?;
    nuo_host::isolated_tool::validate(&exe)
}

/// Offline distribution installs grant trust automatically. Neither introducing
/// an isolated tool nor replacing one with trusted code is permitted here.
pub(super) fn check_distribution(pkg: &Package, target: &Path) -> Result<()> {
    if pkg.isolated() {
        return Err("isolated tools require explicit, separate owner approval".into());
    }
    if target.try_exists().map_err(error)? {
        check_tool_upgrade_compatibility(target, pkg)?;
    }
    Ok(())
}

pub(super) fn check_replacement(old: &Package, new: &Package) -> Result<()> {
    if old.isolated() != new.isolated() {
        return Err("refusing to change tool isolation during an upgrade".into());
    }
    if old.isolated() && old.digest != new.digest {
        policy::validate_upgrade(&old.manifest, &new.manifest)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn package(runtime: &str, version: &str, digest: &str) -> Package {
        Package {
            kind: Kind::Tool,
            id: "sealed-math".into(),
            digest: digest.into(),
            dir: PathBuf::new(),
            manifest: json!({
                "schema_version":1, "name":"Sealed math", "id":"sealed-math",
                "description":"An isolated tool", "runtime":runtime, "version":version,
                "command":["bin/sealed-math"], "permissions":{"confined":true},
                "provides":{"tools":["sealed_math"]}
            }),
            ui: Default::default(),
            files: vec![],
        }
    }

    #[test]
    fn replacement_cannot_change_isolation_or_reuse_a_version() {
        let old = package(policy::RUNTIME, "1.0.0", "old");
        let native = package("stdio", "2.0.0", "new");
        assert!(check_replacement(&old, &native).is_err());
        assert!(check_replacement(&native, &old).is_err());
        check_replacement(&old, &old).unwrap();
        for version in ["1.0.0", "0.9.0", "1.0.0+new"] {
            assert!(check_replacement(&old, &package(policy::RUNTIME, version, "new")).is_err());
        }
        check_replacement(&old, &package(policy::RUNTIME, "1.0.1", "new")).unwrap();
    }

    #[test]
    fn automatic_trust_and_source_substitution_are_rejected() {
        let root = tempfile::tempdir().unwrap();
        let dest = root.path().join("stage");
        let isolated = package(policy::RUNTIME, "1.0.0", "old");
        assert!(check_distribution(&isolated, &dest).is_err());
        let native = package("stdio", "1.0.0", "old");
        let manifest = root.path().join("tool.toml");
        let bin = root.path().join("bin");
        fs::create_dir(&bin).unwrap();
        fs::write(bin.join("sealed-math"), b"#!/bin/sh\nexit 0\n").unwrap();
        fs::write(&manifest, toml::to_string(&native.manifest).unwrap()).unwrap();
        assert!(stage_isolated(root.path()).is_err());
        fs::write(&manifest, toml::to_string(&isolated.manifest).unwrap()).unwrap();
        assert!(stage_isolated(root.path()).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn isolated_payload_has_no_linked_files_or_directories() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let tmp = private_dir(&std::env::temp_dir()).unwrap();
        let path = tmp.path();
        assert_eq!(path.metadata().unwrap().permissions().mode() & 0o077, 0);
        let manifest = path.join("tool.toml");
        let bin = path.join("bin");
        let file = path.join("program");
        fs::write(&file, "data").unwrap();
        symlink(&file, &manifest).unwrap();
        assert!(regular(&manifest).is_err());
        fs::remove_file(&manifest).unwrap();
        fs::write(&manifest, "manifest").unwrap();
        symlink(path, &bin).unwrap();
        assert!(check_files(path, "bin/program").is_err());
        fs::remove_file(&bin).unwrap();
        fs::create_dir(&bin).unwrap();
        symlink(&file, bin.join("program")).unwrap();
        assert!(regular(&bin.join("program")).is_err());
    }
}
