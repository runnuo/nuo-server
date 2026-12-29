//! Daemon startup and periodic storage maintenance.
use crate::hosting::registry::ThreadRegistry;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;
/// Execute the bounded `Storage` startup stage off the async worker pool:
/// open/migrate durable storage (reporting live migration steps via
/// `ServerPhase::Initializing`), enforce `ensure_ready()`
/// `[INV-SRVPHASE-06]`).
pub(super) async fn initialize_storage(registry: &Arc<ThreadRegistry>) -> Result<(), String> {
    let registry_for_obs = Arc::downgrade(registry);
    let observer: nuo_persistence::db::MigrationObserver = Arc::new(move |progress| {
        let Some(reg) = registry_for_obs.upgrade() else {
            return;
        };
        let detail = match progress {
            nuo_persistence::db::MigrationProgress::BackingUp { target_version } => {
                nuo_protocol::StorageInitDetail::BackingUp { target_version }
            }
            nuo_persistence::db::MigrationProgress::Migrating { step, total, name } => {
                nuo_protocol::StorageInitDetail::Migrating {
                    step,
                    total,
                    name: name.to_string(),
                }
            }
            nuo_persistence::db::MigrationProgress::Verifying => {
                nuo_protocol::StorageInitDetail::Verifying
            }
        };
        reg.set_server_phase(nuo_protocol::ServerPhase::initializing_with(
            nuo_protocol::ServerInitStage::Storage,
            Some(detail),
            Some(crate::daemon::shutdown::unix_now_ms()),
        ));
    });
    let writer = tokio::task::spawn_blocking(move || {
        nuo_persistence::db::PersistenceHandle::open(&nuo_host::paths::get(), Some(observer))
    })
    .await
    .map_err(|error| format!("storage initialization task failed: {error}"))??;
    registry.storage.install(writer)?;
    registry.start_persistence_health_monitor();
    Ok(())
}

/// Execute the bounded `Runtime` startup stage off the async worker pool:
/// load shared runtime configuration and start server-level monitors.
pub(super) async fn initialize_runtime(registry: &Arc<ThreadRegistry>) -> Result<(), String> {
    let config = tokio::task::spawn_blocking(nuo_persistence::config::Config::load)
        .await
        .map_err(|error| format!("runtime config initialization task failed: {error}"))?;
    registry.install_config(config).await;
    registry.start_server_task_monitor();
    Ok(())
}
/// Never overlap scans, even if one takes longer than the interval.
pub(super) fn start_maintenance(
    handle: nuo_persistence::db::PersistenceHandle,
    cancel: CancellationToken,
) {
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = cancel.cancelled() => break,
                _ = tokio::time::sleep(std::time::Duration::from_secs(24 * 60 * 60)) => {
                    let handle = handle.clone();
                    if let Err(error) = tokio::task::spawn_blocking(move || maintain(handle)).await {
                        tracing::warn!(%error, "storage maintenance task failed");
                    }
                }
            }
        }
    });
}

fn maintain(handle: nuo_persistence::db::PersistenceHandle) {
    let report = match handle
        .perform_storage_maintenance_blocking(nuo_persistence::DEFAULT_BACKUP_RETENTION_LIMIT)
    {
        Ok(report) => report,
        Err(error) => {
            tracing::warn!(%error, "storage maintenance failed");
            return;
        }
    };
    if let Some(journal) = &report.journal {
        log_journal_usage(journal);
    }
    if report.reclaimed_blobs > 0
        || report.expired_preimages > 0
        || report.created_backup.is_some()
        || report.created_role_memory_backup.is_some()
        || report.created_journal_backup.is_some()
    {
        tracing::info!(
            blobs = report.reclaimed_blobs,
            bytes = report.reclaimed_blob_bytes,
            expired_preimages = report.expired_preimages,
            backup = ?report.created_backup,
            role_memory_backup = ?report.created_role_memory_backup,
            journal_backup = ?report.created_journal_backup,
            pruned_backups = report.pruned_backups,
            "storage maintenance: reclaimed unreferenced data and refreshed rolling snapshots"
        );
    }
}

fn log_journal_usage(report: &nuo_persistence::db::JournalMaintenance) {
    tracing::info!(
        compacted = report.compacted_sessions,
        failed = report.failed_sessions,
        logical_bytes_before = report.before.logical_bytes(),
        logical_bytes_after = report.after.logical_bytes(),
        segment_bytes = report.after.segment_bytes,
        checkpoint_bytes = report.after.checkpoint_bytes,
        "session journal maintenance"
    );
}

/// Run once per daemon startup, scoped to its database.
pub(super) async fn catch_up_projections(handle: nuo_persistence::db::PersistenceHandle) {
    let outcome = tokio::task::spawn_blocking(move || {
        // Do this once after Ready so even a dormant, multi-segment legacy
        // session benefits on a desktop that rarely stays up for 24 hours.
        match handle.compact_journals_blocking() {
            Ok(report) => log_journal_usage(&report),
            Err(error) => tracing::warn!(%error, "startup journal maintenance failed"),
        }
        nuo_persistence::thread::catch_up_projections_for(&handle)
    })
    .await;
    match outcome {
        Ok(Ok(0)) => {}
        Ok(Ok(count)) => {
            tracing::info!(repaired = count, "projection catch-up repaired sessions");
        }
        Ok(Err(error)) => tracing::warn!(%error, "projection catch-up failed"),
        Err(error) => tracing::warn!(%error, "projection catch-up task failed"),
    }
}
