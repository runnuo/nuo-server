//! Select restartable services at boot. Never run the ledger scan on a Tokio worker.
use nuo_persistence::task_ledger::{TaskLedgerRow, load_all};
use nuo_protocol::{JobKind, JobSpec};

fn restart_command(spec: JobSpec) -> Option<String> {
    match spec {
        JobSpec::Process {
            task_kind: JobKind::Service,
            restart: Some(_),
            command,
            ..
        } => Some(command),
        _ => None,
    }
}

pub(super) async fn candidates(
    writer: nuo_persistence::db::PersistenceHandle,
) -> Vec<(String, String)> {
    tokio::task::spawn_blocking(move || {
        load_all(&writer)
            .into_iter()
            .filter_map(|TaskLedgerRow { job_id, spec, .. }| Some((job_id, restart_command(spec)?)))
            .collect()
    })
    .await
    .unwrap_or_else(|error| {
        tracing::warn!(%error, "service restart scan failed");
        Vec::new()
    })
}

#[test]
fn only_services_with_restart_policy_are_rehosted() {
    let process = |task_kind, restart| JobSpec::Process {
        command: "worker".into(),
        label: None,
        cwd: None,
        detached: false,
        task_kind,
        readiness: None,
        restart,
    };
    let policy = || {
        Some(nuo_protocol::RestartPolicy {
            max_retries: 3,
            backoff_ms: 500,
        })
    };
    assert_eq!(
        restart_command(process(JobKind::Service, policy())).as_deref(),
        Some("worker")
    );
    assert_eq!(restart_command(process(JobKind::Service, None)), None);
    assert_eq!(
        restart_command(process(JobKind::Interactive, policy())),
        None
    );
}
