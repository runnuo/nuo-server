//! Shared action discovery and authorization for daemon clients.
use super::{
    granted,
    ledger::{EventId, PREFIX, Record},
    signals,
    view::{schedule_config, schedule_state, stored_record},
};
use nuo_persistence::config::{Config, Schedule};
use nuo_protocol::plugin::runtime::{WorkflowRuntime, WorkflowState};

pub(super) fn snapshot(
    plan: Option<&Schedule>,
    state: WorkflowState,
    record: Option<&Record>,
    signal_pending: Option<bool>,
) -> WorkflowRuntime {
    let now = jiff::Timestamp::now();
    let last = record.and_then(|r| r.history.front());
    let eligible_at = match state {
        WorkflowState::Watching => record
            .and_then(|r| plan.and_then(|p| r.due(p)))
            .filter(|t| *t > now),
        WorkflowState::Waiting => record.and_then(|r| plan.and_then(|p| r.due(p))),
        WorkflowState::Pending => plan.and_then(|p| p.at),
        _ => None,
    };
    WorkflowRuntime {
        readiness: None,
        state,
        attempts: record.map_or(0, |r| r.attempts),
        max_runs: plan.and_then(|p| p.max_runs),
        active_since: record.and_then(|r| r.active.as_ref()).map(|a| a.started),
        last_outcome: last.map(|h| h.outcome),
        last_finished: last.map(|h| h.finished),
        eligible_at,
        backoff_until: record
            .filter(|_| matches!(state, WorkflowState::Watching | WorkflowState::Waiting))
            .and_then(|r| plan.and_then(|p| r.backoff_until(p)))
            .filter(|t| *t > now),
        signal_pending,
        max_cost_nano_usd: plan
            .and_then(|p| p.app.as_ref())
            .and_then(|p| p.max_cost_nano_usd),
        usage: record
            .and_then(|r| r.app.as_ref())
            .map(|a| a.usage())
            .unwrap_or_default(),
    }
}

pub(super) fn signal_pending(
    plan: &Schedule,
    record: Option<&Record>,
) -> Result<Option<bool>, String> {
    let Some(topic) = &plan.on_event else {
        return Ok(None);
    };
    Ok(Some(signals::latest_sync(topic)?.is_some_and(|token| {
        record.is_none_or(|r| r.accepts(&EventId::Signal(token)))
    })))
}

// Only mounted revisions expose actions. Loading a module grants no access
// to other sessions, the schedule ledger, or the event publisher.
pub(crate) async fn extensions(
    owner: bool,
    host: &dyn super::ControlHost,
) -> Result<String, String> {
    let cfg = tokio::task::spawn_blocking(schedule_config)
        .await
        .map_err(|e| e.to_string())??;
    let checks = if owner {
        Some(super::readiness::Checks::capture(host, &cfg).await?)
    } else {
        None
    };
    tokio::task::spawn_blocking(move || catalog(cfg, checks))
        .await
        .map_err(|e| e.to_string())?
}

fn catalog(cfg: Config, mut checks: Option<super::readiness::Checks>) -> Result<String, String> {
    use nuo_protocol::plugin::bundle::Binding;
    let owner = checks.is_some();
    let mut out = Vec::new();
    let plans = cfg.schedules.iter().filter_map(|plan| {
        let spec = plan.app.as_ref()?;
        (owner || !spec.remote_actions.is_empty()).then_some((plan, spec))
    });
    let records = nuo_persistence::db::read_local_kv_keys(
        &nuo_host::paths::get(),
        plans.clone().map(|(p, _)| format!("{PREFIX}{}", p.id)),
    )?;
    for (plan, spec) in plans {
        let Ok(mut revision) = nuo_plugin_host::app::revision(&spec.sha256) else {
            continue;
        };
        if revision.manifest.id != spec.id
            || revision.manifest.orchestration.state_version != spec.state_version
        {
            continue;
        }
        if !owner {
            revision.manifest.inputs.clear();
            revision
                .manifest
                .actions
                .retain(|a| spec.remote_actions.contains(&a.id));
            if revision.manifest.actions.is_empty() {
                continue;
            }
        }
        let key = format!("{PREFIX}{}", plan.id);
        let stored = records
            .get(&key)
            .map(|raw| Record::parse(&key, raw))
            .transpose();
        let record = stored.as_ref().ok().and_then(Option::as_ref);
        let mut state = if stored.is_err() {
            WorkflowState::Unavailable
        } else {
            schedule_state(&cfg, Some(plan), record)
        };
        let record = record.filter(|_| state != WorkflowState::Conflict);
        let pending = if owner && state == WorkflowState::Watching {
            signal_pending(plan, record).unwrap_or_else(|_| {
                state = WorkflowState::Unavailable;
                None
            })
        } else {
            None
        };
        let can_trigger = state == WorkflowState::Watching
            && triggerable(&cfg, plan)
            && revision
                .manifest
                .actions
                .iter()
                .any(|a| a.operation == nuo_protocol::plugin::bundle::Operation::Trigger);
        out.push(Binding {
            runtime: checks.as_mut().map(|checks| {
                let mut runtime = snapshot(Some(plan), state, record, pending);
                if !matches!(state, WorkflowState::Conflict | WorkflowState::Unavailable) {
                    runtime.readiness =
                        Some(checks.inspect(&cfg, plan, spec, &revision.manifest, &runtime.usage));
                }
                runtime
            }),
            schedule: plan.id.clone(),
            revision,
            can_trigger,
        });
    }
    serde_json::to_string(&out).map_err(|e| e.to_string())
}

fn triggerable(cfg: &Config, plan: &nuo_persistence::config::Schedule) -> bool {
    plan.enabled
        && granted(cfg, plan)
        && plan.on_event.is_some()
        && cfg
            .schedules
            .iter()
            .filter(|p| p.on_event == plan.on_event)
            .count()
            == 1
}

pub(crate) fn invoke(
    request: nuo_protocol::plugin::bundle::Invocation,
    owner: bool,
) -> Result<String, String> {
    use nuo_protocol::plugin::bundle::{Operation, text_view};
    let cfg = schedule_config()?;
    let plan = cfg
        .schedules
        .iter()
        .find(|p| p.id == request.schedule)
        .ok_or("missing plan")?;
    let spec = plan
        .app
        .as_ref()
        .filter(|a| a.sha256 == request.digest)
        .ok_or("plan revision changed")?;
    if !owner && !spec.remote_actions.contains(&request.action) {
        return Err("action not shared".into());
    }
    let rev = nuo_plugin_host::app::revision(&spec.sha256)?;
    if rev.manifest.id != spec.id || rev.manifest.orchestration.state_version != spec.state_version
    {
        return Err("extension identity mismatch".into());
    }
    let action = rev
        .manifest
        .actions
        .iter()
        .find(|a| a.id == request.action)
        .ok_or("unknown extension action")?;
    if (action.operation == Operation::Trigger) != request.event_id.is_some() {
        return Err("only trigger actions require an event ID".into());
    }
    let stored = stored_record(&plan.id)?;
    let record = stored.as_ref();
    let state = schedule_state(&cfg, Some(plan), record);
    if state == WorkflowState::Conflict {
        return Err("schedule identity conflict".into());
    }
    let view = match action.operation {
        Operation::Status => text_view(format!(
            "{} · {} · {} attempts",
            plan.id,
            state.label(),
            record.map_or(0, |r| r.attempts)
        )),
        Operation::Report => {
            if record
                .and_then(|r| r.app.as_ref())
                .is_some_and(|app| app.revision != spec.sha256)
            {
                return Err("last report belongs to another revision".into());
            }
            if let Some(last) = record.and_then(|r| r.history.front())
                && let Some(structured) = &last.structured
            {
                let projected = if owner {
                    std::borrow::Cow::Borrowed(structured)
                } else {
                    std::borrow::Cow::Owned(structured.public_view())
                };
                projected.to_ui_view(&plan.id, Some(last.finished), Some(last.outcome))
            } else {
                let text: String = record
                    .and_then(|r| r.history.front())
                    .map_or("No completed run", |h| h.detail.as_str())
                    .chars()
                    .filter(|c| !c.is_control() || *c == '\n')
                    .collect();
                text_view(text)
            }
        }
        Operation::Trigger => {
            if !triggerable(&cfg, plan) || state != WorkflowState::Watching {
                return Err("requires a watching schedule with a dedicated event topic".into());
            }
            let result = signals::emit(
                plan.on_event.as_deref().ok_or("no topic")?,
                request.event_id.as_deref().ok_or("missing event ID")?,
            )?;
            text_view(
                if result["accepted"] == true {
                    "Run requested"
                } else {
                    "Event already received"
                }
                .to_owned(),
            )
        }
    };
    serde_json::to_string(&view).map_err(|e| e.to_string())
}
