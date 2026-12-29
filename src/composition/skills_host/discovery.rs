//! Skill discovery across project, user, configured, and remote sources.
use super::SkillsConfig;
use super::metadata::parse_skill_metadata;
use super::remote::{cached_remote_roots, fetch_remote_repo};
use crate::security::inventory::{SHARED_SKILLS, checked_skill_root};
use nuo_host::paths;
use nuo_protocol::WorkspaceTrustState;
use nuo_skills::{DiscoveryResult, ShadowedSkill};
use nuo_skills::{Skill, SkillScope};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

fn user_roots(dirs: &paths::Dirs) -> impl Iterator<Item = PathBuf> {
    dirs.shared_skills_home()
        .and_then(|home| checked_skill_root(&home, SHARED_SKILLS).ok())
        .into_iter()
        .chain([dirs.user_skills_dir()])
}

fn project_roots(config: &SkillsConfig) -> impl Iterator<Item = PathBuf> + '_ {
    let paths = crate::security::inventory::domain_paths(nuo_protocol::TrustDomain::Skills);
    paths.into_iter().filter_map(|path| {
        let root = config.project_root.as_deref()?;
        checked_skill_root(root, path).ok()
    })
}
const MAX_SCAN_DEPTH: usize = 8;

#[cfg(test)]
pub async fn discover_all_with_trust_state(
    config: &SkillsConfig,
    trust_state: WorkspaceTrustState,
) -> DiscoveryResult {
    scan(config, trust_state, true).await
}

pub(super) async fn scan(
    config: &SkillsConfig,
    trust_state: WorkspaceTrustState,
    include_remote: bool,
) -> DiscoveryResult {
    let mut result = DiscoveryResult::default();
    // name -> position in `result.skills`. Scanning runs lowest- to
    // highest-priority; `upsert_skill` makes the last claimant of a name win
    // while preserving the first-seen position for stable catalog ordering.
    let mut index: HashMap<String, usize> = HashMap::new();

    for source in skill_sources(config, trust_state, include_remote).await {
        match source {
            SkillSource::Local {
                root,
                scope,
                quarantined,
            } => {
                discover_local_skills(&root, scope, quarantined, config, &mut index, &mut result);
            }
            SkillSource::Remote { roots } => {
                for root in roots {
                    discover_local_skills(
                        &root,
                        SkillScope::Remote,
                        false,
                        config,
                        &mut index,
                        &mut result,
                    );
                }
            }
        }
    }

    // Both project directories may override the same non-project skill.
    // Keep one notice and report the final winner.
    for shadow in &mut result.shadowed {
        if let Some(i) = index.get(&shadow.name) {
            shadow.winner_source.clone_from(&result.skills[*i].source);
        }
    }
    result
}

enum SkillSource {
    Local {
        root: PathBuf,
        scope: SkillScope,
        quarantined: bool,
    },
    Remote {
        roots: Vec<PathBuf>,
    },
}

async fn skill_sources(
    config: &SkillsConfig,
    trust_state: WorkspaceTrustState,
    include_remote: bool,
) -> Vec<SkillSource> {
    let mut sources: Vec<SkillSource> = Vec::new();
    let dirs = paths::get();

    // 1. Remote skill repositories (lowest priority).
    //    When a fetch fails (network down, server error), fall back to the
    //    last successful download's cache so a transient outage never silently
    //    removes skills — the cache-as-fallback pattern every remote catalog
    //    in nuo uses. `include_remote == false` skips the fetch entirely and
    // uses only the cache, keeping startup off the network.
    for url in &config.urls {
        if include_remote {
            match fetch_remote_repo(url).await {
                Ok(roots) if !roots.is_empty() => {
                    sources.push(SkillSource::Remote { roots });
                }
                Ok(_) => {}
                Err(e) => {
                    tracing::warn!(
                        "failed to fetch remote skill repo '{}': {}; falling back to cache",
                        url,
                        e
                    );
                    let cached = cached_remote_roots(url);
                    if !cached.is_empty() {
                        tracing::info!("using {} cached skills from '{}'", cached.len(), url);
                        sources.push(SkillSource::Remote { roots: cached });
                    }
                }
            }
        } else {
            let cached = cached_remote_roots(url);
            if !cached.is_empty() {
                sources.push(SkillSource::Remote { roots: cached });
            }
        }
    }

    // Shared user skills precede user-specific Nuo overrides.
    sources.extend(user_roots(&dirs).map(|root| SkillSource::Local {
        root,
        scope: SkillScope::User,
        quarantined: false,
    }));

    // 2.5 Role-scoped skills ($XDG_DATA_HOME/nuo-server/roles/<name>/skills).
    if let Some(role) = &config.role {
        sources.push(SkillSource::Local {
            root: dirs.role_skills_dir(role),
            scope: SkillScope::Role,
            quarantined: false,
        });
    }

    // 3. Configured extra paths.
    for path in &config.paths {
        let expanded = expand_tilde(path);
        sources.push(SkillSource::Local {
            root: expanded,
            scope: SkillScope::Extra,
            quarantined: false,
        });
    }

    for root in project_roots(config) {
        sources.push(SkillSource::Local {
            root,
            scope: SkillScope::Repo,
            quarantined: !trust_state.is_trusted(),
        });
    }
    sources
}

/// Collect all directory roots that may hold discoverable skills for reactive file watching.
pub fn discoverable_skill_directories(config: &SkillsConfig) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let paths_helper = paths::get();

    dirs.extend(user_roots(&paths_helper));

    // 1.5 Role-scoped skills ($XDG_DATA_HOME/nuo-server/roles/<name>/skills)
    if let Some(role) = &config.role {
        dirs.push(paths_helper.role_skills_dir(role));
    }

    // 2. Configured extra paths
    for path in &config.paths {
        dirs.push(expand_tilde(path));
    }

    // Cache writes are the output of a scan. Watching them would retrigger downloads.
    dirs.extend(project_roots(config));
    dirs
}

/// Insert a skill, or — when a higher-priority source already claimed the
/// same name — override the earlier entry in place. Scanning runs from lowest
/// to highest priority, so the last source to claim a name wins, while the
/// first-seen position is preserved for stable catalog ordering.
///
/// Returns a [`ShadowedSkill`] record when the winner is project-local
/// ([`SkillScope::Repo`]) and the loser was not: that is the injection-visible
/// case (a repo silently overriding the user's own skill). Same-scope and
/// lower-scope-wins replacements are routine priority resolution and are not
/// reported.
fn upsert_skill(
    skills: &mut Vec<Skill>,
    index: &mut HashMap<String, usize>,
    skill: Skill,
) -> Option<ShadowedSkill> {
    match index.get(&skill.name).copied() {
        Some(i) => {
            let shadowed = (skill.scope == SkillScope::Repo && skills[i].scope != SkillScope::Repo)
                .then(|| ShadowedSkill {
                    name: skill.name.clone(),
                    overridden_scope: skills[i].scope,
                    winner_source: skill.source.clone(),
                });
            skills[i] = skill;
            shadowed
        }
        None => {
            index.insert(skill.name.clone(), skills.len());
            skills.push(skill);
            None
        }
    }
}

fn discover_local_skills(
    root: &Path,
    scope: SkillScope,
    quarantined: bool,
    config: &SkillsConfig,
    index: &mut HashMap<String, usize>,
    result: &mut DiscoveryResult,
) {
    if !root.is_dir() {
        return;
    }

    for entry in skill_documents(root, None).flatten() {
        let source = entry.path();
        let skill_root = source.parent().unwrap_or(root);
        match parse_skill_metadata(source, skill_root, scope, !quarantined) {
            Ok(mut skill) => {
                skill.quarantined = quarantined;
                if config.is_disabled(&skill.name) {
                    skill.enabled = false;
                }
                if let Some(shadowed) = upsert_skill(&mut result.skills, index, skill) {
                    result.shadowed.push(shadowed);
                }
            }
            Err(e) => result.errors.push(e),
        }
    }
}

/// Discovery and installation must agree on which documents declare a name.
/// The root itself can be hidden, but nested hidden directories are ignored.
fn skill_documents<'a>(
    root: &'a Path,
    exclude: Option<&'a Path>,
) -> impl Iterator<Item = walkdir::Result<walkdir::DirEntry>> + 'a {
    walkdir::WalkDir::new(root)
        .max_depth(MAX_SCAN_DEPTH)
        .follow_links(false)
        .follow_root_links(false)
        .into_iter()
        .filter_entry(move |entry| {
            entry.depth() == 0
                || (Some(entry.path()) != exclude
                    && !entry.file_name().as_encoded_bytes().starts_with(b"."))
        })
        .filter(|entry| match entry {
            Ok(e) => e.file_type().is_file() && e.file_name() == "SKILL.md",
            Err(_) => true,
        })
}

/// A directory can declare a different name in its frontmatter. Refuse
/// duplicate names in the same root, even when the destination is vacant.
pub(super) fn check_install_conflict(
    root: &Path,
    destination: &Path,
    name: &str,
) -> Result<(), String> {
    if !root.exists() {
        return Ok(());
    }
    for entry in skill_documents(root, Some(destination)) {
        let entry = entry.map_err(|e| e.to_string())?;
        if let Some(dir) = entry.path().parent()
            && let Ok(skill) = parse_skill_metadata(entry.path(), dir, SkillScope::User, false)
            && skill.name == name
        {
            return Err(format!(
                "skill name '{name}' is already declared by {}",
                entry.path().display()
            ));
        }
    }
    Ok(())
}

fn expand_tilde(path: &str) -> PathBuf {
    if let Some(rest) = path.strip_prefix("~/") {
        paths::home_dir()
            .map(|h| h.join(rest))
            .unwrap_or_else(|| PathBuf::from(path))
    } else {
        PathBuf::from(path)
    }
}

#[cfg(test)]
mod tests;
