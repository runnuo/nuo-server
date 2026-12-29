//! Owner-only skill installation. The profile owns the receipts; an installed
//! directory remains a portable skill with exactly the reviewed files.
mod snapshot;
mod transaction;

use crate::security::inventory::{PROJECT_SKILLS, SHARED_SKILLS, checked_skill_root};
use nuo_host::{
    fsutil::FileLock,
    paths::{self, Dirs},
    secure_file,
};
use nuo_protocol::{
    PackageKind, SkillInstallTarget as Target, SkillPackagePlan as Plan,
    SkillPackageRequest as Request,
    package::{content_digest, valid_id},
};
use sha2::{Digest, Sha256};
use snapshot::{Snapshot, check_name};
use std::{
    path::{Path, PathBuf},
    sync::LazyLock,
};
use tokio::sync::broadcast;

/// A watch cannot be registered against a directory before its first install.
pub(super) static CHANGES: LazyLock<broadcast::Sender<PathBuf>> =
    LazyLock::new(|| broadcast::channel(32).0);

fn error(e: impl std::fmt::Display) -> String {
    e.to_string()
}

struct Location {
    target: Target,
    root: PathBuf,
    receipts: PathBuf,
}

fn canonical_project_skills(project: &mut String, root: &str) -> Result<PathBuf, String> {
    let path = Path::new(project.as_str());
    if !path.is_absolute() || !path.is_dir() {
        return Err("skill project must be an absolute server directory".into());
    }
    let path = path.canonicalize().map_err(error)?;
    *project = path
        .to_str()
        .ok_or("skill project must be UTF-8")?
        .to_owned();
    checked_skill_root(&path, root)
}

impl Location {
    fn resolve(dirs: &Dirs, mut target: Target) -> Result<Self, String> {
        let root = match &mut target {
            Target::User => checked_skill_root(&dirs.data_dir, "skills")?,
            Target::SharedUser => checked_skill_root(
                &dirs
                    .shared_skills_home()
                    .ok_or("no shared home directory")?,
                SHARED_SKILLS,
            )?,
            Target::Role { role } => {
                if !valid_id(role) || nuo_plugin_host::roles::canonical_role_id(role)? != *role {
                    return Err("invalid role for skill installation".into());
                }
                checked_skill_root(&dirs.data_dir, &format!("roles/{role}/skills"))?
            }
            Target::Project { project } => canonical_project_skills(project, PROJECT_SKILLS)?,
            Target::SharedProject { project } => canonical_project_skills(project, SHARED_SKILLS)?,
        };
        let key = hex::encode(Sha256::digest(root.as_os_str().as_encoded_bytes()));
        let receipts = dirs.skill_receipts_dir().join(key);
        Ok(Self {
            target,
            root,
            receipts,
        })
    }

    fn receipt(&self, name: &str) -> PathBuf {
        self.receipts.join(format!("{name}.json"))
    }

    fn installed(&self, name: &str) -> Result<Option<Plan>, String> {
        check_name(name)?;
        let dir = self.root.join(name);
        let bytes = match secure_file::read_private(&self.receipt(name)) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return match dir.symlink_metadata() {
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
                    Err(e) => Err(error(e)),
                    Ok(_) => Err(format!(
                        "refusing to replace unmanaged path {}",
                        dir.display()
                    )),
                };
            }
            Err(e) => return Err(error(e)),
        };
        let mut plan: Plan = serde_json::from_slice(&bytes).map_err(error)?;
        if plan.name != name
            || Path::new(&plan.path) != dir
            || plan.target != self.target
            || content_digest(PackageKind::Skill, &plan.files)? != plan.digest
        {
            return Err("invalid skill receipt or different installation scope".into());
        }
        plan.modified = !Snapshot::matches(&dir, &plan);
        Ok(Some(plan))
    }

    fn list(&self) -> Result<Vec<Plan>, String> {
        let entries = match self.receipts.read_dir() {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(error(e)),
        };
        let mut plans = Vec::new();
        for entry in entries {
            let path = entry.map_err(error)?.path();
            if path.extension().is_some_and(|ext| ext == "json")
                && let Some(name) = path.file_stem().and_then(|p| p.to_str())
                && let Some(plan) = self.installed(name)?
            {
                plans.push(plan);
            }
        }
        plans.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(plans)
    }

    fn plan(&self, snapshot: &Snapshot, previous: Option<&Plan>) -> Result<Plan, String> {
        let name = &snapshot.name;
        let path = self.root.join(name);
        super::discovery::check_install_conflict(&self.root, &path, name)?;
        let path = path
            .to_str()
            .ok_or("skill destination must be UTF-8")?
            .to_owned();
        let previous_digest = previous.map(|p| p.digest.clone());
        let modified = previous.is_some_and(|p| p.modified);
        let binding = serde_json::to_vec(&(
            "nuo.skill.plan/1",
            &self.target,
            &path,
            name,
            &snapshot.digest,
            &previous_digest,
            modified,
        ))
        .map_err(error)?;
        Ok(Plan {
            name: name.clone(),
            path,
            target: self.target.clone(),
            previous_digest,
            digest: snapshot.digest.clone(),
            expected_plan: hex::encode(Sha256::digest(binding)),
            files: snapshot.files.clone(),
            instructions: snapshot.instructions.clone(),
            modified,
        })
    }
}

pub(crate) fn manage(request: Request) -> Result<String, String> {
    run(&paths::get(), request)
}

fn run(dirs: &Dirs, request: Request) -> Result<String, String> {
    let target = match &request {
        Request::Preview { target, .. }
        | Request::Install { target, .. }
        | Request::List { target }
        | Request::Uninstall { target, .. } => target.clone(),
    };
    let mutation = matches!(request, Request::Install { .. } | Request::Uninstall { .. });
    let location = Location::resolve(dirs, target)?;
    let _lock = if mutation {
        Some(FileLock::acquire(&location.receipts).map_err(error)?)
    } else {
        None
    };
    let plan = match request {
        Request::List { .. } => return serde_json::to_string(&location.list()?).map_err(error),
        Request::Uninstall {
            name,
            expected_digest,
            ..
        } => {
            let installed = location
                .installed(&name)?
                .ok_or("no managed skill with that name")?;
            if installed.digest != expected_digest || installed.modified {
                return Err("skill has changed; preserving local files".into());
            }
            transaction::apply(&location, Some(&installed), None)?;
            installed
        }
        Request::Preview { ref source, .. } | Request::Install { ref source, .. } => {
            let snapshot = Snapshot::read(Path::new(source))?;
            let previous = location.installed(&snapshot.name)?;
            let plan = location.plan(&snapshot, previous.as_ref())?;
            if let Request::Install { expected_plan, .. } = request {
                if plan.expected_plan != expected_plan {
                    return Err("skill plan has changed; preview it again".into());
                }
                if plan.modified {
                    return Err("installed skill has local changes; preserving local files".into());
                }
                if plan.previous_digest.as_ref() != Some(&plan.digest) {
                    transaction::apply(&location, previous.as_ref(), Some((&plan, &snapshot)))?;
                }
            }
            plan
        }
    };
    if mutation {
        let _ = CHANGES.send(location.root);
    }
    serde_json::to_string(&plan).map_err(error)
}

#[cfg(test)]
mod tests;
