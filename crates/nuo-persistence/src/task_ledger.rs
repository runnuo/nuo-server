//! Durable task outcomes. The daemon decides which services to restart.
use crate::db::PersistenceHandle;
use nuo_protocol::{BackgroundJobOutcome, JobSpec, JobState};
const LEDGER_PREFIX: &str = "task:";

/// One durable task row.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct TaskLedgerRow {
    pub job_id: String,
    pub spec: JobSpec,
    /// The terminal state at settle time (services keep their last known
    /// state; a rehosted service overwrites this on its next settle).
    pub state: JobState,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_path: Option<String>,
    /// Session that owned the task, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
}

/// Persist a settled task's outcome (best-effort: the ledger must never
/// break task execution).
pub fn record_outcome(
    writer: &PersistenceHandle,
    outcome: &BackgroundJobOutcome,
    owner_session: Option<String>,
) {
    let row = TaskLedgerRow {
        job_id: outcome.job_id.0.clone(),
        spec: outcome.spec.clone(),
        state: outcome.state.clone(),
        summary: outcome.summary.clone(),
        log_path: outcome.log_path.as_ref().map(|p| p.display().to_string()),
        session_id: owner_session,
    };
    match serde_json::to_string(&row) {
        Ok(json) => {
            if let Err(error) =
                writer.set_kv_blocking(format!("{LEDGER_PREFIX}{}", outcome.job_id.0), json)
            {
                tracing::warn!(%error, job = %outcome.job_id.0, "task ledger write failed");
            }
        }
        Err(error) => {
            tracing::warn!(%error, job = %outcome.job_id.0, "task ledger serialize failed");
        }
    }
}

/// Load every ledger row whose key starts with the task prefix.
pub fn load_all(writer: &PersistenceHandle) -> Vec<TaskLedgerRow> {
    let Ok(reader) = writer.reader() else {
        tracing::warn!("task ledger scan failed: no reader");
        return Vec::new();
    };
    let keys = match reader.list_kv_keys_with_prefix(LEDGER_PREFIX) {
        Ok(keys) => keys,
        Err(error) => {
            tracing::warn!(%error, "task ledger scan failed");
            return Vec::new();
        }
    };
    keys.iter()
        .filter_map(|key| {
            reader
                .get_kv(key)
                .ok()
                .flatten()
                .and_then(|json| serde_json::from_str(&json).ok())
        })
        .collect()
}

/// Remove ledger rows outside the supplied set of jobs.
pub fn prune(writer: &PersistenceHandle, keep: &[String]) {
    let Ok(reader) = writer.reader() else {
        return;
    };
    let keys = match reader.list_kv_keys_with_prefix(LEDGER_PREFIX) {
        Ok(keys) => keys,
        Err(_) => return,
    };
    for key in keys {
        let job = key.strip_prefix(LEDGER_PREFIX).unwrap_or(&key).to_string();
        if !keep.contains(&job)
            && let Err(error) = writer.delete_kv_blocking(key.clone())
        {
            tracing::warn!(%error, key = %key, "task ledger prune failed");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A store-private actor over a temp database: the same write path
    /// production uses, without touching the user's real `nuo.db`.
    fn writer() -> (PersistenceHandle, tempfile::TempDir) {
        let tmp = tempfile::tempdir().unwrap();
        let handle = PersistenceHandle::spawn(tmp.path().join("nuo.db"), None);
        (handle, tmp)
    }

    fn outcome(restart: Option<nuo_protocol::RestartPolicy>) -> BackgroundJobOutcome {
        BackgroundJobOutcome {
            job_id: nuo_protocol::JobId::new("svc"),
            spec: JobSpec::Process {
                command: "sleep 30".into(),
                label: Some("ledger-test".into()),
                cwd: None,
                detached: false,
                task_kind: nuo_protocol::JobKind::Service,
                readiness: None,
                restart,
            },
            state: JobState::Failed {
                duration_ms: 10,
                exit_code: 1,
                error: "crashed".into(),
            },
            summary: "tail".into(),
            log_path: None,
        }
    }

    #[test]
    fn record_then_load_roundtrips_restart_policy() {
        let (writer, _tmp) = writer();

        let with_policy = outcome(Some(nuo_protocol::RestartPolicy {
            max_retries: 3,
            backoff_ms: 500,
        }));
        record_outcome(&writer, &with_policy, None);

        let without_policy = outcome(None);
        record_outcome(&writer, &without_policy, None);

        let rows = load_all(&writer);
        assert_eq!(rows.len(), 2, "both settles persisted");
        // Owner recorded when supplied (D5 ownership pass-through).
        assert!(
            rows.iter().all(|r| r.session_id.is_none()),
            "None-owner settles carry no session"
        );

        let saved = rows
            .iter()
            .find(|r| r.job_id == with_policy.job_id.0)
            .unwrap();
        assert_eq!(saved.spec, with_policy.spec);
        assert_eq!(saved.summary, "tail");
    }

    #[test]
    fn prune_keeps_listed_jobs_only() {
        let (writer, _tmp) = writer();
        let keep_me = outcome(None);
        let drop_me = outcome(None);
        record_outcome(&writer, &keep_me, None);
        record_outcome(&writer, &drop_me, None);

        prune(&writer, std::slice::from_ref(&keep_me.job_id.0));

        let rows = load_all(&writer);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].job_id, keep_me.job_id.0);
    }
}
