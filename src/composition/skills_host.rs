//! Session-scoped skill discovery, download, trust and filesystem watching.
mod discovery;
pub(crate) mod managed;
mod metadata;
mod remote;
use crate::security::workspace::WorkspaceSecurityStore;
use nuo_persistence::config::SkillsConfig;
use nuo_skills::{DiscoveryResult, SkillDiscovery, SkillRegistry};
use std::sync::Arc;

struct ServerSkills {
    config: SkillsConfig,
    security: Arc<WorkspaceSecurityStore>,
}

use nuo_skills::{SkillContent, SkillLoadError};
impl ServerSkills {
    fn project_state(&self) -> nuo_protocol::WorkspaceTrustState {
        self.config
            .project_root
            .as_deref()
            .map_or(nuo_protocol::WorkspaceTrustState::Absent, |root| {
                self.security.snapshot(root).skills
            })
    }
}

#[async_trait::async_trait]
impl SkillDiscovery for ServerSkills {
    async fn load(&self, skill: &nuo_skills::Skill) -> Result<SkillContent, SkillLoadError> {
        let skill = skill.clone();
        let root = self.config.project_root.clone();
        let security = self.security.clone();
        tokio::task::spawn_blocking(move || {
            if skill.scope == nuo_skills::SkillScope::Repo
                && !root
                    .as_ref()
                    .is_some_and(|path| security.snapshot(path).skills.is_trusted())
            {
                return Err(SkillLoadError::Stale(format!(
                    "Project skill '{}' is no longer trusted. Review it and run `/trust skills`.",
                    skill.name
                )));
            }
            Ok(SkillContent {
                body: metadata::load_body(&skill).map_err(SkillLoadError::Unavailable)?,
                files: metadata::list_skill_files(&skill.root),
            })
        })
        .await
        .map_err(|error| SkillLoadError::Unavailable(error.to_string()))?
    }

    async fn scan(&self, include_remote: bool) -> DiscoveryResult {
        let result = discovery::scan(&self.config, self.project_state(), include_remote).await;
        for error in &result.errors {
            tracing::warn!(%error, "skill discovery failed");
        }
        result
    }
}

pub async fn load_local(
    config: &SkillsConfig,
    security: Arc<WorkspaceSecurityStore>,
) -> SkillRegistry {
    SkillRegistry::load_local(Arc::new(ServerSkills {
        config: config.clone(),
        security,
    }))
    .await
}
/// Spawn a reactive, platform-agnostic filesystem watcher on all
/// discoverable skill root paths via the shared [`nuo_host::FsWatcher`] hub
///
/// Whenever a file change occurs, automatically re-runs discovery. The
/// watcher task exits promptly when `cancel` fires, dropping its RAII
/// [`nuo_host::WatchSubscription`] and releasing all watch references.
pub fn spawn_reactive_watcher(
    registry: &SkillRegistry,
    config: &SkillsConfig,
    fs_watcher: &nuo_host::FsWatcher,
    cancel: tokio_util::sync::CancellationToken,
) -> tokio::task::JoinHandle<()> {
    let roots = discovery::discoverable_skill_directories(config);
    let mut changes = managed::CHANGES.subscribe();
    let mut subscription = fs_watcher.subscribe();

    for root in &roots {
        let _ = subscription.watch_if_exists(root, true);
    }

    let registry = registry.clone();

    tokio::spawn(async move {
        // Immediate initial discovery on startup: populates the registry
        // (and refreshes remote sources) while remaining cancellable.
        tokio::select! {
            biased;
            () = cancel.cancelled() => return,
            () = registry.reload() => {}
        }

        loop {
            tokio::select! {
                biased;
                () = cancel.cancelled() => break,
                change = changes.recv() => {
                    if let Ok(root) = change && !roots.contains(&root) {
                        continue;
                    }
                    for root in &roots {
                        let _ = subscription.watch_if_exists(root, true);
                    }
                }
                event = subscription.recv() => {
                    let Some(event) = event else { break };
                    tracing::debug!("reactive skill filesystem event: {:?}, reloading...", event.kind);
                }
            }
            tokio::select! {
                biased;
                () = cancel.cancelled() => break,
                () = registry.reload() => {}
            }
        }
        // `subscription` drops here, decrementing refcounts and unwatching
        // any root whose refcount hits zero ([INV-WATCH-02]).
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn test_store(root: &std::path::Path) -> Arc<WorkspaceSecurityStore> {
        Arc::new(WorkspaceSecurityStore::load_from(root.join("trust.db")))
    }
    #[tokio::test]
    async fn a_modified_skill_cannot_be_read_from_a_previously_trusted_snapshot() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let dir = root.join(".nuo/skills/checked");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("SKILL.md");
        std::fs::write(&path, "---\nname: checked\n---\nverified").unwrap();
        let security = test_store(root);
        security
            .trust_domain(root, nuo_protocol::TrustDomain::Skills)
            .unwrap();
        let source = ServerSkills {
            config: SkillsConfig {
                project_root: Some(root.to_path_buf()),
                ..Default::default()
            },
            security,
        };
        let skill = source
            .scan(false)
            .await
            .skills
            .into_iter()
            .find(|s| s.name == "checked")
            .unwrap();
        assert!(matches!(source.load(&skill).await, Ok(content) if content.body=="verified"));
        std::fs::write(path, "---\nname: checked\n---\nchanged").unwrap();
        assert!(matches!(
            source.load(&skill).await,
            Err(SkillLoadError::Stale(_))
        ));
    }

    #[tokio::test]
    async fn reactive_watcher_reloads_on_file_change() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let project_root = tmp.path().to_path_buf();
        let skills_dir = project_root.join(".nuo/skills/demo");
        std::fs::create_dir_all(&skills_dir).unwrap();
        std::fs::write(
            skills_dir.join("SKILL.md"),
            "---\nname: demo\ndescription: initial\n---\n# Demo\n",
        )
        .unwrap();

        let config = SkillsConfig {
            project_root: Some(project_root.clone()),
            ..Default::default()
        };

        let registry = load_local(&config, test_store(tmp.path())).await;
        assert_eq!(
            registry.lock().get("demo").map(|s| s.description.clone()),
            Some("initial".to_string())
        );

        // Spawn reactive watcher on a shared FsWatcher hub
        let hub = nuo_host::FsWatcher::new(std::time::Duration::from_millis(50)).expect("hub");
        let cancel = tokio_util::sync::CancellationToken::new();
        let watcher_task = spawn_reactive_watcher(&registry, &config, &hub, cancel.clone());
        assert!(hub.is_watching(project_root.join(".nuo/skills")));

        // Write updated skill file
        std::fs::write(
            skills_dir.join("SKILL.md"),
            "---\nname: demo\ndescription: updated reactively\n---\n# Demo\n",
        )
        .unwrap();

        // Wait for debounce and reload
        let mut reloaded = false;
        for _ in 0..40 {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            if let Some(skill) = registry.lock().get("demo")
                && skill.description == "updated reactively"
            {
                reloaded = true;
                break;
            }
        }
        assert!(
            reloaded,
            "registry should automatically update via reactive fs watcher"
        );

        // Cancelling the session token terminates the task and unwatches all roots ([INV-WATCH-03])
        cancel.cancel();
        tokio::time::timeout(std::time::Duration::from_secs(2), watcher_task)
            .await
            .expect("watcher task must exit promptly on cancel")
            .expect("watcher task must not panic");
        assert_eq!(hub.watched_path_count(), 0);
        assert_eq!(hub.total_ref_count(), 0);
    }

    #[tokio::test]
    async fn reactive_watcher_populates_empty_registry_on_startup() {
        let temp = tempfile::tempdir().unwrap();
        let project_root = temp.path().to_path_buf();
        let skills_dir = project_root.join(".nuo/skills/demo");
        std::fs::create_dir_all(&skills_dir).unwrap();
        std::fs::write(
            skills_dir.join("SKILL.md"),
            "---\nname: demo\ndescription: auto-loaded on startup\n---\n# Demo\n",
        )
        .unwrap();

        let config = SkillsConfig {
            project_root: Some(project_root.clone()),
            ..Default::default()
        };

        // Registry starts empty
        let registry = SkillRegistry::with_source(Arc::new(ServerSkills {
            config: config.clone(),
            security: test_store(temp.path()),
        }));
        assert!(registry.lock().list().is_empty());

        // Spawn reactive watcher
        let hub = nuo_host::FsWatcher::new(std::time::Duration::from_millis(50)).expect("hub");
        let cancel = tokio_util::sync::CancellationToken::new();
        let watcher_task = spawn_reactive_watcher(&registry, &config, &hub, cancel.clone());

        // Must populate automatically without manual reload or /trust
        let mut loaded = false;
        for _ in 0..40 {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            if registry.lock().get("demo").is_some() {
                loaded = true;
                break;
            }
        }
        assert!(
            loaded,
            "empty registry must be populated automatically on watcher startup"
        );

        cancel.cancel();
        let _ = tokio::time::timeout(std::time::Duration::from_secs(2), watcher_task).await;
        assert_eq!(hub.watched_path_count(), 0);
    }
}
