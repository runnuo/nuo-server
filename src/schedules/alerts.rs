//! A notification is a hint to read a committed report. No alert opens a
//! thread, invokes a provider, or carries findings to a different owner.
use super::{
    granted,
    ledger::{PREFIX, Reason, Record, Update},
    signals,
};
use nuo_persistence::{
    config::{Config, Notify, Schedule},
    db::{PersistenceHandle, read_store},
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ScheduleAlert {
    pub schedule_id: String,
    pub attempt: u64,
    pub count: usize,
    pub high: usize,
    pub completion: Option<Reason>,
}

impl ScheduleAlert {
    pub(super) fn from_update(row: &Record, update: &Update) -> Self {
        Self {
            schedule_id: row.id.clone(),
            completion: row.completion(update.attempt),
            attempt: update.attempt,
            count: update.findings.len(),
            high: update.high(),
        }
    }
}

pub(crate) fn tracked(config: &Config, session_id: &str, plan: &Schedule) -> bool {
    plan.session == session_id
        && plan.enabled
        && granted(config, plan)
        && plan.tracking.is_some_and(|t| t.notify != Notify::Off)
}

pub(crate) async fn latest_alert(
    db: &PersistenceHandle,
    config: &Config,
    session_id: &str,
) -> Result<Option<ScheduleAlert>, String> {
    let plans: Vec<_> = config
        .schedules
        .iter()
        .filter(|p| tracked(config, session_id, p))
        .cloned()
        .collect();
    if plans.is_empty() {
        return Ok(None);
    }
    read_store(db, move |reader| {
        let mut newest = None;
        for plan in plans {
            let key = format!("{PREFIX}{}", plan.id);
            let Some(raw) = reader.get_kv(&key).map_err(|e| e.to_string())? else {
                continue;
            };
            let row = Record::parse(&key, &raw)?;
            if !row.matches(&plan) {
                continue;
            }
            let ack = signals::read_ack(&row.id)?;
            let high_only = plan.tracking.is_some_and(|t| t.notify == Notify::High);
            let Some(update) = row.alerts.iter().find(|a| {
                a.attempt > ack
                    && (!high_only || a.high() > 0 || row.completion(a.attempt).is_some())
            }) else {
                continue;
            };
            let mut notice = ScheduleAlert::from_update(&row, update);
            if high_only {
                notice.count = notice.high;
            }
            if newest.as_ref().is_none_or(|(at, _)| update.at > *at) {
                newest = Some((update.at, notice));
            }
        }
        Ok(newest.map(|(_, notice)| notice))
    })
    .await
}
