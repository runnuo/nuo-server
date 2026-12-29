//! Passive review alerts. Never put a finding, prompt or other model text on
//! the notice channel. The owner can inspect the durable report separately.
use super::*;
use crate::schedules::{CompletionReason, ScheduleAlert, latest_alert, tracked};
use nuo_persistence::config::{CollaborationConfig, Config, Notify};
use nuo_protocol::{AgentNotice, NoticeKind, NoticeSeverity, NoticeSource, RoundEvent};

const LEGACY_PREFIX: &str = "scout/";
const SCHEDULE_PREFIX: &str = "schedule/";
pub(crate) fn is_schedule_notice(id: &str) -> bool {
    id.starts_with(SCHEDULE_PREFIX) || id.starts_with(LEGACY_PREFIX)
}

fn notice(config: &Config, session_id: &str, alert: &ScheduleAlert) -> Option<AgentResponse> {
    let plan = config
        .schedules
        .iter()
        .find(|p| p.id == alert.schedule_id)?;
    if !tracked(config, session_id, plan)
        || plan.validate().is_err()
        || alert.attempt == 0
        || alert.high > alert.count
    {
        return None;
    }
    let ScheduleAlert {
        schedule_id,
        attempt,
        count,
        high,
        completion,
    } = alert;
    let count = if plan.tracking?.notify == Notify::High {
        high
    } else {
        count
    };
    if (*count == 0 && completion.is_none())
        || (completion.is_some() && plan.goal.is_none() && plan.team.is_none())
    {
        return None;
    }
    let severity = if *high > 0 {
        NoticeSeverity::Warning
    } else {
        NoticeSeverity::Info
    };
    let noun = if *count == 1 { "finding" } else { "findings" };
    let status = match completion {
        Some(CompletionReason::Stopped | CompletionReason::Completed) => " · final report",
        Some(CompletionReason::BudgetExhausted) => " · attempt budget exhausted",
        Some(CompletionReason::CycleCostLimit) => " · cycle spend threshold reached",
        Some(CompletionReason::TotalCostLimit) => " · lifetime spend threshold reached",
        Some(CompletionReason::CostUnknown) => " · cost unknown, patrol stopped",
        Some(CompletionReason::ReportFailed) => " · final report unavailable",
        None => "",
    };
    let (prefix, label) = if plan.app.is_some() {
        (SCHEDULE_PREFIX, "Schedule")
    } else {
        (LEGACY_PREFIX, "Scout")
    };
    let notice = AgentNotice {
        // A commit racing with attach can be visible through both paths.
        // One identity allows the forwarder to coalesce those two deliveries.
        id: format!("{prefix}{schedule_id}/{attempt}"),
        kind: NoticeKind::ReviewAlert,
        severity,
        title: format!(
            "{label} {schedule_id} · run {attempt}{status} · {count} new or updated {noun} ({high} high priority)"
        ),
        body: Some(format!(
            "Run `nuo-server schedule show {schedule_id}` to review the report."
        )),
        source: NoticeSource::Harness,
    };
    Some(nuo_agent::orchestration::round_response(
        session_id,
        RoundEvent::Notice(notice),
    ))
}

impl ThreadRegistry {
    /// Post-commit, best effort. Never claim or resume a thread to notify it.
    pub(crate) async fn notify_schedule(&self, session_id: &str, alert: &ScheduleAlert) {
        let Some(entry) = self.get(session_id).await else {
            return;
        };
        if entry.session.id().await != session_id {
            return;
        }
        let config = self.shared_config.read().await;
        let Some(response) = notice(&config, session_id, alert) else {
            return;
        };
        let sessions = self.sessions.lock().await;
        if sessions
            .get(session_id)
            .is_some_and(|live| Arc::ptr_eq(live, &entry))
            && !entry.cancel.is_cancelled()
        {
            let _ = entry.events.send(response);
        }
    }

    /// Resolve one unread alert for this subscription only. No broadcast on
    /// reconnect, no implicit acknowledgement and no config lock across I/O.
    pub(crate) async fn schedule_on_attach(
        &self,
        session_id: &str,
        handle: &AttachHandle,
    ) -> Option<AgentResponse> {
        let snapshot = {
            let current = self.shared_config.read().await;
            if !current
                .schedules
                .iter()
                .any(|p| tracked(&current, session_id, p))
            {
                return None;
            }
            // A silent upstream plan may authorize an on_change subscriber.
            Config {
                schedules: current
                    .schedules
                    .iter()
                    .filter(|p| p.session == session_id)
                    .cloned()
                    .collect(),
                collaboration: CollaborationConfig {
                    spawn: current.collaboration.spawn.clone(),
                    ..Default::default()
                },
                ..Default::default()
            }
        };
        let db = self.storage.database().ok()?;
        let alert = match latest_alert(db, &snapshot, session_id).await {
            Ok(alert) => alert?,
            Err(error) => {
                tracing::warn!(%error, "could not load unread schedule alert");
                return None;
            }
        };
        if handle.session_id().await != session_id {
            return None;
        }
        let current = self.shared_config.read().await;
        let entry = self.get(session_id).await?;
        if entry.cancel.is_cancelled()
            || !entry.events.same_channel(&handle.events())
            || !current
                .schedules
                .iter()
                .filter(|p| p.session == session_id)
                .eq(&snapshot.schedules)
        {
            return None;
        }
        notice(&current, session_id, &alert)
    }
}
