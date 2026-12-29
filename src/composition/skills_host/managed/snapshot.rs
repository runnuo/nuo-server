//! Read the full package once. The bytes hashed for approval are the only
//! bytes an installation can write, even if the source changes afterwards.

use super::{Plan, error};
use crate::composition::skills_host::metadata;
use nuo_protocol::{PackageKind, package::content_digest};
use nuo_skills::SkillScope;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::File,
    io::{Read, Write},
    path::Path,
};

const MAX_BYTES: u64 = 64 * 1024 * 1024;
const MAX_FILES: usize = 256;

pub(super) struct Snapshot {
    pub name: String,
    pub instructions: String,
    pub files: BTreeMap<String, String>,
    pub digest: String,
    contents: BTreeMap<String, Vec<u8>>,
}

pub(super) fn check_name(name: &str) -> Result<(), String> {
    if !nuo_protocol::package::valid_id(name) {
        return Err(
            "invalid skill name (use 1–64 lowercase letters or digits separated by single hyphens)"
                .into(),
        );
    }
    Ok(())
}

fn read_regular(path: &Path, limit: u64, _installed: bool) -> Result<Vec<u8>, String> {
    let mut options = File::options();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path).map_err(error)?;
    let meta = file.metadata().map_err(error)?;
    if !meta.is_file() || meta.len() > limit {
        return Err(format!(
            "expected a regular file within the skill size limit at {}",
            path.display()
        ));
    }
    // Mode is deliberately excluded from portable digests. A changed mode
    // on a privately installed file is still a local edit to preserve.
    #[cfg(unix)]
    if _installed {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o7777 != 0o600 {
            return Err(format!("skill file mode changed at {}", path.display()));
        }
    }
    let mut bytes = Vec::new();
    file.take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(error)?;
    if bytes.len() as u64 > limit {
        return Err("skill exceeds size limit".into());
    }
    Ok(bytes)
}

impl Snapshot {
    pub(super) fn read(root: &Path) -> Result<Self, String> {
        Self::capture(root, false)
    }

    fn capture(root: &Path, installed: bool) -> Result<Self, String> {
        let meta = root.symlink_metadata().map_err(error)?;
        if !root.is_absolute() || !meta.is_dir() || meta.is_symlink() {
            return Err("expected an absolute skill directory without links".into());
        }
        let mut contents = BTreeMap::new();
        let mut files = BTreeMap::new();
        let mut remaining = MAX_BYTES;
        let mut directories = Vec::new();
        for entry in walkdir::WalkDir::new(root)
            .min_depth(1)
            .follow_root_links(false)
        {
            let entry = entry.map_err(error)?;
            let path = entry.path();
            let relative = path.strip_prefix(root).map_err(error)?;
            let key = relative.to_str().ok_or("skill paths must be UTF-8")?;
            #[cfg(windows)]
            let key = &key.replace('\\', "/");
            if !nuo_protocol::package::valid_asset_path(key) {
                return Err(format!("unsupported skill path: {key:?}"));
            }
            if entry.file_type().is_dir() {
                if directories.len() >= MAX_FILES {
                    return Err("too many skill directories".into());
                }
                directories.push(format!("{key}/"));
                continue;
            }
            if !entry.file_type().is_file()
                || files.len() >= MAX_FILES
                || (key != "SKILL.md" && entry.file_name().eq_ignore_ascii_case("SKILL.md"))
            {
                return Err(format!(
                    "unsupported skill entry or file limit reached: {key}"
                ));
            }
            let limit = if key == "SKILL.md" {
                remaining.min(metadata::MAX_SKILL_BYTES)
            } else {
                remaining
            };
            let bytes = read_regular(path, limit, installed)?;
            remaining -= bytes.len() as u64;
            files.insert(key.to_owned(), hex::encode(Sha256::digest(&bytes)));
            contents.insert(key.to_owned(), bytes);
        }
        // Empty directories have no digest and cannot be silently discarded.
        for prefix in directories {
            if files
                .range(prefix.clone()..)
                .next()
                .is_none_or(|(key, _)| !key.starts_with(&prefix))
            {
                return Err(format!("empty skill directory: {prefix}"));
            }
        }
        let instructions = std::str::from_utf8(contents.get("SKILL.md").ok_or("missing SKILL.md")?)
            .map_err(error)?
            .to_owned();
        if instructions.contains('\0') {
            return Err("invalid SKILL.md".into());
        }
        let skill = metadata::parse_skill_from_str(
            &root.join("SKILL.md"),
            root,
            SkillScope::User,
            false,
            &instructions,
        )?;
        check_name(&skill.name)?;
        let digest = content_digest(PackageKind::Skill, &files)?;
        Ok(Self {
            name: skill.name,
            instructions,
            digest,
            files,
            contents,
        })
    }

    pub(super) fn matches(root: &Path, plan: &Plan) -> bool {
        Self::capture(root, true).is_ok_and(|actual| {
            actual.name == plan.name && actual.files == plan.files && actual.digest == plan.digest
        })
    }

    pub(super) fn write(&self, path: &Path) -> Result<(), String> {
        for (entry, bytes) in &self.contents {
            let dest = path.join(entry);
            std::fs::create_dir_all(dest.parent().ok_or("invalid skill path")?).map_err(error)?;
            // Scripts are regular data. Never propagate mode bits or invoke hooks.
            let mut file = nuo_host::secure_file::create_new_private_file(&dest).map_err(error)?;
            file.write_all(bytes).map_err(error)?;
            file.sync_all().map_err(error)?;
        }
        Ok(())
    }
}
