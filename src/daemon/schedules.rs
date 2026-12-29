//! Bind the scheduler to the daemon's session registry and drain budget.
use crate::{
    hosting::registry::ThreadRegistry,
    schedules::{Executor, serve},
};
use nuo_persistence::{
    config::{Config, ScheduleSettings},
    db::PersistenceHandle,
};
use std::{path::PathBuf, sync::Arc, time::Duration};
use tokio_util::sync::CancellationToken;

pub(super) fn start(
    registry: Arc<ThreadRegistry>,
    db: PersistenceHandle,
    shutdown: CancellationToken,
) -> tokio::task::JoinHandle<()> {
    let config = registry.schedule_config();
    let path = Config::server_config_file_path();
    let mut subscription = registry.shared_fs_watcher().map(|fs| fs.subscribe());
    if let (Some(dir), Some(watch)) = (path.parent(), subscription.as_mut())
        && let Err(error) = watch.watch(dir, false)
    {
        tracing::warn!(%error, "schedule configuration will use periodic refresh");
        subscription = None;
    }
    let receiver = registry.clone();
    let sync_target = registry.clone();
    let executor: Executor = Arc::new(move |dispatch, cancel| {
        let registry = registry.clone();
        Box::pin(async move { registry.run_scheduled(dispatch, &cancel).await })
    });
    tokio::spawn(async move {
        // Subscribe before the initial read to cover edits during startup.
        let initial = refresh(&config, path.clone()).await;
        if let Some(grants) = initial.spawn {
            sync_target.sync_live_spawn_grants(grants).await;
        }
        if let Some(workflows) = initial.workflows {
            sync_target.sync_live_workflow_grants(workflows).await;
        }
        let (notices, mut inbox) = tokio::sync::mpsc::channel(64);
        let engine = super::task_fault_tolerance::supervise_loop("schedules", || {
            serve(
                db.clone(),
                config.clone(),
                executor.clone(),
                notices.clone(),
                shutdown.clone(),
            )
        });
        let changes = async {
            let mut fallback = tokio::time::interval(Duration::from_secs(5));
            fallback.tick().await;
            loop {
                tokio::select! {
                    biased;
                    _ = shutdown.cancelled() => return,
                    _ = fallback.tick() => {}
                    event = async {
                        match &mut subscription {
                            Some(watch) => watch.recv().await,
                            None => std::future::pending().await,
                        }
                    } => match event {
                        None => {
                            subscription = None;
                            continue;
                        }
                        Some(event) => {
                            let relevant = event.paths.iter().any(|p| {
                                p.file_name() == path.file_name() || Some(p.as_path()) == path.parent()
                            });
                            if !relevant {
                                continue;
                            }
                        }
                    }
                }
                let delta = refresh(&config, path.clone()).await;
                if let Some(grants) = delta.spawn {
                    sync_target.sync_live_spawn_grants(grants).await;
                }
                if let Some(workflows) = delta.workflows {
                    sync_target.sync_live_workflow_grants(workflows).await;
                }
            }
        };
        let delivery = async {
            loop {
                tokio::select! {
                    biased;
                    _ = shutdown.cancelled() => break,
                    Some((session,alert)) = inbox.recv() => {
                        receiver.notify_schedule(&session, &alert).await;
                    }
                }
            }
        };
        tokio::join!(engine, changes, delivery);
    })
}

#[derive(Default)]
struct CollaborationRefresh {
    spawn: Option<Option<Vec<String>>>,
    workflows: Option<Vec<String>>,
}

async fn refresh(config: &crate::SharedConfig, path: PathBuf) -> CollaborationRefresh {
    // Serialize refresh with owner edits so an earlier read cannot restore a stale plan.
    let mut current = config.write().await;
    let parsed = tokio::task::spawn_blocking(move || ScheduleSettings::read(&path))
        .await
        .map_err(|e| e.to_string())
        .and_then(|parsed| parsed);
    match parsed {
        Ok(settings) => {
            let spawn_changed = current.collaboration.spawn != settings.spawn
                || current.collaboration.delegated_tools != settings.delegated_tools;
            let workflows_changed = current.collaboration.workflows != settings.workflows;
            current.schedules = settings.schedules;
            current.collaboration.spawn = settings.spawn.clone();
            current.collaboration.delegated_tools = settings.delegated_tools;
            current.collaboration.workflows = settings.workflows.clone();
            CollaborationRefresh {
                spawn: spawn_changed.then_some(settings.spawn),
                workflows: workflows_changed.then_some(settings.workflows),
            }
        }
        Err(error) => {
            // Suspend scheduled work and custom delegated reads until a
            // complete configuration can be read. Retain interactive defaults.
            if !current.schedules.is_empty() {
                tracing::error!(%error, "suspending schedules until server.toml is valid");
            }
            current.schedules.clear();
            let revoked = !current.collaboration.delegated_tools.is_empty();
            current.collaboration.delegated_tools.clear();
            CollaborationRefresh {
                spawn: revoked.then(|| current.collaboration.spawn.clone()),
                ..Default::default()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn delegated_tools_refresh_even_with_unchanged_spawn_roles() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("server.toml");
        let config = Arc::new(tokio::sync::RwLock::new(Config::default()));
        let base = "[collaboration]\nspawn = ['scout']\n";
        std::fs::write(&path, base).unwrap();
        refresh(&config, path.clone()).await;
        std::fs::write(
            &path,
            format!("{base}delegated_tools = ['scout/db/lookup']"),
        )
        .unwrap();
        let granted = refresh(&config, path.clone()).await;
        assert_eq!(granted.spawn, Some(Some(vec!["scout".into()])));
        assert_eq!(config.read().await.collaboration.delegated_tools.len(), 1);
        std::fs::write(&path, format!("{base}delegated_tools = ['scout/db/*']")).unwrap();
        assert!(refresh(&config, path.clone()).await.spawn.is_some());
        assert!(config.read().await.collaboration.delegated_tools.is_empty());
        std::fs::write(
            &path,
            format!("{base}delegated_tools = ['scout/db/lookup']"),
        )
        .unwrap();
        assert!(refresh(&config, path.clone()).await.spawn.is_some());
        std::fs::write(&path, base).unwrap();
        let revoked = refresh(&config, path).await;
        assert!(revoked.spawn.is_some());
        assert!(config.read().await.collaboration.delegated_tools.is_empty());
    }

    #[tokio::test]
    async fn invalid_edits_suspend_plans_and_a_valid_owner_file_restores_them() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("server.toml");
        let config = Arc::new(tokio::sync::RwLock::new(Config::default()));
        let example = include_str!("../../docs/examples/scouts/server.toml");
        std::fs::write(&file, example).unwrap();
        refresh(&config, file.clone()).await;
        assert_eq!(config.read().await.schedules.len(), 2);
        assert!(config.read().await.schedules.iter().all(|p| !p.enabled));

        let active = example.replace("enabled = false", "enabled = true");
        std::fs::write(&file, &active).unwrap();
        refresh(&config, file.clone()).await;
        assert!(config.read().await.schedules[0].enabled);
        std::fs::write(&file, "[[schedules]]\nid = ").unwrap();
        refresh(&config, file.clone()).await;
        assert!(config.read().await.schedules.is_empty());
        assert_eq!(
            config.read().await.collaboration.spawn,
            Some(vec!["scout".into()])
        );

        std::fs::write(&file, active).unwrap();
        refresh(&config, file.clone()).await;
        assert_eq!(config.read().await.schedules.len(), 2);
        std::fs::remove_file(&file).unwrap();
        refresh(&config, file).await;
        assert!(config.read().await.schedules.is_empty());
    }

    #[test]
    fn shipped_goal_starts_paused_with_explicit_controller_and_reviewer_grants() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("server.toml");
        std::fs::write(&path, include_str!("../../docs/examples/scouts/goal.toml")).unwrap();
        let settings = ScheduleSettings::read(&path).unwrap();
        assert_eq!(settings.schedules.len(), 1);
        let plan = &settings.schedules[0];
        assert!(!plan.enabled);
        assert_eq!(plan.role, "scout");
        assert_eq!(plan.max_runs, Some(6));
        assert_eq!(plan.goal.as_ref().unwrap().delegates, ["reviewer"]);
        assert_eq!(settings.spawn.unwrap(), ["scout", "reviewer"]);
    }

    #[test]
    fn shipped_event_example_starts_paused_with_local_review_only() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("server.toml");
        std::fs::write(
            &path,
            include_str!("../../docs/examples/scouts/events.toml"),
        )
        .unwrap();
        let settings = ScheduleSettings::read(&path).unwrap();
        assert_eq!(settings.schedules.len(), 2);
        let watch = &settings.schedules[0];
        let review = &settings.schedules[1];
        assert!(!watch.enabled && !review.enabled);
        assert_eq!(review.on_change.as_ref(), Some(&watch.id));
        assert_eq!(review.session, watch.session);
        assert_eq!(
            watch.tracking.unwrap().notify,
            nuo_persistence::config::Notify::Off
        );
        assert_eq!(
            review.tracking.unwrap().notify,
            nuo_persistence::config::Notify::High
        );
    }
}
