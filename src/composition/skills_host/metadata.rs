use nuo_skills::{Skill, SkillDependency, SkillPolicy, SkillScope};
use serde::Deserialize;
use std::path::Path;

pub(super) fn load_body(skill: &Skill) -> Result<String, String> {
    let raw = std::fs::read_to_string(&skill.source)
        .map_err(|e| format!("failed to read '{}': {e}", skill.source.display()))?;
    Ok(split_frontmatter(&raw).1.trim().to_owned())
}

const MAX_LISTED_SKILL_FILES: usize = 10;

/// Collect auxiliary files inside a skill's directory (excluding `SKILL.md`).
pub(super) fn list_skill_files(root: &std::path::Path) -> Vec<String> {
    if !root.is_dir() {
        return Vec::new();
    }
    let mut files: Vec<String> = Vec::new();
    for entry in walkdir::WalkDir::new(root)
        .max_depth(2)
        .sort_by_file_name()
        .into_iter()
        .filter_map(|e| e.ok())
    {
        if !entry.file_type().is_file() {
            continue;
        }
        let path = entry.path();
        if path.file_name().map(|n| n == "SKILL.md").unwrap_or(false) {
            continue;
        }
        if let Ok(rel) = path.strip_prefix(root) {
            files.push(rel.to_string_lossy().to_string());
        }
        if files.len() >= MAX_LISTED_SKILL_FILES {
            break;
        }
    }
    files
}

/// Raw frontmatter extracted from a `SKILL.md` file.
#[derive(Debug, Deserialize, Default)]
struct SkillFrontmatter {
    name: Option<String>,
    description: Option<String>,
    #[serde(rename = "short-description")]
    short_description: Option<String>,
    version: Option<String>,
    #[serde(default)]
    tags: Vec<String>,
    policy: Option<SkillPolicy>,
    #[serde(default)]
    dependencies: Vec<SkillDependency>,
}

/// Parse a skill file's frontmatter into a [`Skill`] without reading its body.
///
/// The body is loaded lazily on demand via `load_body` (typically
/// through the skill discovery port) — so
/// discovering a large catalog costs only the frontmatter reads, and body text
/// enters memory only when a skill is actually used.
///
/// `root` is the skill directory; `source` is the `SKILL.md` path inside it.
/// If the file has no YAML frontmatter, the name is derived from the parent
/// directory.
pub fn parse_skill_metadata(
    source: &Path,
    root: &Path,
    scope: SkillScope,
    enabled: bool,
) -> Result<Skill, String> {
    let raw = std::fs::read_to_string(source)
        .map_err(|e| format!("failed to read '{}': {}", source.display(), e))?;
    parse_skill_from_str(source, root, scope, enabled, &raw)
}

/// Parse skill content already loaded into memory (e.g. from a compile-time
/// embed). Shares schema interpretation with [`parse_skill_metadata`] so the
/// on-disk and embedded paths can never drift.
pub fn parse_skill_from_str(
    source: &Path,
    root: &Path,
    scope: SkillScope,
    enabled: bool,
    raw: &str,
) -> Result<Skill, String> {
    let (frontmatter, _body) = split_frontmatter(raw);
    let meta: SkillFrontmatter = if frontmatter.is_empty() {
        SkillFrontmatter::default()
    } else {
        serde_yaml::from_str(frontmatter)
            .map_err(|e| format!("invalid frontmatter in '{}': {}", source.display(), e))?
    };

    let name = meta
        .name
        .or_else(|| default_skill_name(source))
        .filter(|n| !n.is_empty())
        .ok_or_else(|| format!("skill file '{}' has no usable name", source.display()))?;

    let description = meta.description.unwrap_or_default();

    Ok(Skill {
        name,
        description,
        short_description: meta.short_description.filter(|s| !s.is_empty()),
        scope,
        source: source.to_path_buf(),
        root: root.to_path_buf(),
        // Body is intentionally left empty at discovery time. It is loaded
        // lazily via `load_body` only when the skill is actually used,
        // so an enabled-but-unused skill never pays the memory cost of its
        // (often large) body.
        content: String::new(),
        policy: meta.policy.unwrap_or_default(),
        dependencies: meta.dependencies,
        tags: meta.tags,
        version: meta.version.filter(|s| !s.is_empty()),
        enabled,
        quarantined: false,
    })
}

fn default_skill_name(source: &Path) -> Option<String> {
    source
        .parent()
        .and_then(|p| p.file_name())
        .or_else(|| source.file_stem())
        .and_then(|n| n.to_str())
        .map(|n| n.trim().to_string())
}

/// Split markdown frontmatter from body. Returns `("", body)` when there is no
/// frontmatter.
fn split_frontmatter(text: &str) -> (&str, &str) {
    let trimmed = text.trim_start();
    if !trimmed.starts_with("---") {
        return ("", trimmed);
    }
    let after_open = &trimmed[3..];
    let Some(close_idx) = after_open.find("---") else {
        return ("", trimmed);
    };
    let frontmatter = after_open[..close_idx].trim();
    let body = &after_open[close_idx + 3..];
    (frontmatter, body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_frontmatter_and_body() {
        let dir = std::env::temp_dir().join(format!("nuo-skill-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("SKILL.md");
        std::fs::write(
            &path,
            "---\nname: rust-expert\ndescription: Rust help\n---\n# Body\nHello",
        )
        .unwrap();

        let skill = parse_skill_metadata(&path, &dir, SkillScope::Repo, true).unwrap();
        assert_eq!(skill.name, "rust-expert");
        assert_eq!(skill.description, "Rust help");
        assert_eq!(skill.scope, SkillScope::Repo);
        // Body is lazy: empty at discovery, present after load_body.
        assert!(skill.content.is_empty());
        assert!(load_body(&skill).unwrap().contains("# Body"));
        assert!(skill.policy.allow_implicit_invocation);
    }

    #[test]
    fn derives_name_from_parent_directory_without_frontmatter() {
        let dir = std::env::temp_dir().join(format!("nuo-skill-{}", uuid::Uuid::new_v4()));
        let root = dir.join("my-skill");
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("SKILL.md");
        std::fs::write(&path, "# Just body").unwrap();

        let skill = parse_skill_metadata(&path, &root, SkillScope::User, true).unwrap();
        assert_eq!(skill.name, "my-skill");
        assert!(skill.description.is_empty());
        assert!(load_body(&skill).unwrap().contains("Just body"));
    }

    #[test]
    fn rejects_empty_name() {
        let dir = std::env::temp_dir().join(format!("nuo-skill-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("SKILL.md");
        std::fs::write(&path, "---\nname: ''\n---\nbody").unwrap();

        assert!(parse_skill_metadata(&path, &dir, SkillScope::Repo, true).is_err());
    }
}
