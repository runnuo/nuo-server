//! Remote skill repository support.
//!
//! A remote skill repo is a directory tree exposed over HTTP(S) with an
//! `index.json` at its root:
//!
//! ```json
//! {
//!   "skills": [
//!     { "name": "my-skill", "files": ["SKILL.md", "reference.md"] }
//!   ]
//! }
//! ```
//!
//! The first load fetches the index and every listed file into a local cache.
//! Subsequent loads reuse the cache unless `reload_skills` is called.
use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::time::Duration;

use nuo_host::paths;

const INDEX_FILE: &str = "index.json";

#[derive(Debug, Deserialize)]
pub struct RemoteSkillEntry {
    pub name: String,
    #[serde(default)]
    pub files: Vec<String>,
}

#[derive(Debug, Deserialize)]
pub struct RemoteSkillIndex {
    #[serde(default)]
    pub skills: Vec<RemoteSkillEntry>,
}

/// Directory where remote skill repos are cached. Resolved via the server's
/// central XDG `Dirs` so `--cache-dir` / `$XDG_CACHE_HOME` /
/// `NUO_SERVER_CACHE_DIR` overrides all land in one place.
pub fn remote_cache_root() -> PathBuf {
    paths::get().remote_skills_cache()
}

/// A GET client over the owned transport.
///
/// One shared connection pool, platform trust roots, and one overall deadline
/// per fetch — the same behaviour the previous `reqwest` client had, without
/// carrying a second HTTP implementation for a catalog download.
struct Fetcher {
    client: netune::Client,
}

impl Fetcher {
    fn new() -> Self {
        Self {
            client: netune::Client::builder()
                .user_agent(format!(
                    "nuo/{} (+ai-coding-agent)",
                    env!("CARGO_PKG_VERSION")
                ))
                .build(),
        }
    }

    async fn get(&self, url: &str) -> Result<Vec<u8>, String> {
        let (target, path) =
            netune::Target::from_url(url).map_err(|e| format!("invalid url '{url}': {e}"))?;
        let head = netune::RequestHead::new(netune::Method::GET, path);
        let fetch = async {
            let mut response = self
                .client
                .request(&target, head, None)
                .await
                .map_err(|error| {
                    // The attempt boundary now returns its evidence. Keep the
                    // stable code and trace id when collapsing to this string API.
                    format!(
                        "{} [{} trace {}]",
                        error,
                        error.diagnostic().code,
                        error.trace().meta.id
                    )
                })?;
            if !response.head.status.is_success() {
                return Err(format!("HTTP {}", response.head.status));
            }
            response
                .body
                .read_to_end()
                .await
                .map_err(|error| format!("{} [{}]", error, error.diagnostic().code))
        };
        let bytes = tokio::time::timeout(Duration::from_secs(30), fetch)
            .await
            .map_err(|_| format!("failed to fetch '{url}': timed out"))?
            .map_err(|e| format!("failed to fetch '{url}': {e}"))?;
        Ok(bytes.to_vec())
    }
}

/// Fetch a remote skill repository and return the cached root directories for
/// each skill that has a `SKILL.md`.
pub async fn fetch_remote_repo(repo_url: &str) -> Result<Vec<PathBuf>, String> {
    let client = Fetcher::new();

    let base = repo_url.trim_end_matches('/');
    let index_url = format!("{}/{}", base, INDEX_FILE);
    let cache_host_dir = host_cache_dir(base);

    let index_bytes = client.get(&index_url).await?;
    let index_text = String::from_utf8_lossy(&index_bytes);
    let index: RemoteSkillIndex = serde_json::from_str(&index_text)
        .map_err(|e| format!("invalid skill index '{}': {}", index_url, e))?;

    let mut roots = Vec::new();
    for entry in index.skills {
        if !entry
            .files
            .iter()
            .any(|f| f.eq_ignore_ascii_case("SKILL.md"))
        {
            continue;
        }
        if !safe_segment(&entry.name)
            || !entry
                .files
                .iter()
                .all(|name| name.split('/').all(safe_segment))
        {
            return Err("invalid path in remote skill index".into());
        }
        let skill_dir = cache_host_dir.join(&entry.name);
        download_skill_files(&client, base, &entry, &skill_dir)
            .await
            .map_err(|e| format!("failed to download skill '{}': {}", entry.name, e))?;
        roots.push(skill_dir);
    }

    Ok(roots)
}

/// Return the cached skill roots for a remote repo **without** fetching —
/// scanning the existing cache directory for subdirectories that contain a
/// `SKILL.md`. This is the fallback when [`fetch_remote_repo`] fails (network
/// down, server error): the last successful download's cached files are reused
/// so a transient outage never silently removes skills.
///
/// Returns an empty vec when the cache directory doesn't exist (first run) or
/// contains no valid skills.
pub fn cached_remote_roots(repo_url: &str) -> Vec<PathBuf> {
    let base = repo_url.trim_end_matches('/');
    cached_roots_in(&host_cache_dir(base))
}

fn cached_roots_in(cache_host_dir: &Path) -> Vec<PathBuf> {
    if cache_host_dir.is_symlink() {
        return Vec::new();
    }
    let Ok(entries) = std::fs::read_dir(cache_host_dir) else {
        return Vec::new();
    };
    entries
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| {
            let path = entry.path();
            // A cached skill root is a subdirectory containing SKILL.md.
            if entry.file_type().ok()?.is_dir() && path.join("SKILL.md").is_file() {
                Some(path)
            } else {
                None
            }
        })
        .collect()
}

async fn download_skill_files(
    client: &Fetcher,
    base: &str,
    entry: &RemoteSkillEntry,
    dest: &Path,
) -> Result<(), String> {
    ensure_directory(dest.parent().ok_or("missing cache root")?).await?;
    ensure_directory(dest).await?;
    for file in &entry.files {
        let url = format!("{base}/{}/{file}", entry.name);
        let path = dest.join(file);
        let mut parent = dest.to_path_buf();
        if let Some((directories, _)) = file.rsplit_once('/') {
            for part in directories.split('/') {
                parent.push(part);
                ensure_directory(&parent).await?;
            }
        }
        let bytes = client.get(&url).await?;
        nuo_host::fsutil::atomic_write_bytes(&path, &bytes)
            .map_err(|e| format!("failed to write '{}': {}", path.display(), e))?;
    }
    Ok(())
}

async fn ensure_directory(path: &Path) -> Result<(), String> {
    tokio::fs::create_dir_all(path)
        .await
        .map_err(|e| e.to_string())?;
    if !tokio::fs::symlink_metadata(path)
        .await
        .map_err(|e| e.to_string())?
        .is_dir()
    {
        return Err(format!("invalid cache directory: {}", path.display()));
    }
    Ok(())
}

fn host_cache_dir(url: &str) -> PathBuf {
    use sha2::{Digest, Sha256};
    remote_cache_root().join(hex::encode(Sha256::digest(url.trim_end_matches('/'))))
}

fn safe_segment(segment: &str) -> bool {
    !segment.is_empty()
        && !matches!(segment, "." | "..")
        && segment
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distinct_repositories_have_distinct_cache_roots() {
        assert_ne!(
            host_cache_dir("https://example.com/a/b"),
            host_cache_dir("https://example.com/a_b")
        );
        assert_ne!(
            host_cache_dir("http://example.com"),
            host_cache_dir("https://example.com")
        );
    }

    #[test]
    fn remote_paths_stay_below_the_skill_directory() {
        for segment in ["", ".", "..", "a/b", "a\\b", "c:", "%2e%2e"] {
            assert!(!safe_segment(segment));
        }
        assert!(safe_segment("SKILL.md"));
    }

    #[test]
    fn cached_remote_roots_returns_empty_for_missing_dir() {
        // A repo URL that has never been fetched has no cache directory.
        let roots = cached_remote_roots("https://nonexistent.example.com/never-fetched");
        assert!(
            roots.is_empty(),
            "missing cache should return empty: {roots:?}"
        );
    }

    #[test]
    fn cached_remote_roots_finds_skill_dirs_with_skill_md() {
        let dir = tempfile::tempdir().unwrap();
        let host = dir.path();
        std::fs::create_dir_all(host.join("valid-skill")).unwrap();
        std::fs::write(host.join("valid-skill/SKILL.md"), "# valid").unwrap();
        std::fs::create_dir_all(host.join("incomplete")).unwrap();
        assert_eq!(cached_roots_in(host), [host.join("valid-skill")]);
    }
}
