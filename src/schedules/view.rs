//! Local owner controls. Only the daemon writes the schedule ledger.
use super::{
    granted,
    ledger::{PREFIX, Reason, Record, Update},
    signals,
    team::Decisions,
};
use nuo_persistence::config::{Config, ScheduleSettings};
use serde_json::{Value, json};
use std::collections::BTreeMap;

// Owner commands need only the schedule declarations and their spawn grants.
pub(super) fn schedule_config() -> Result<Config, String> {
    let settings = ScheduleSettings::read(&Config::server_config_file_path())?;
    let mut cfg = Config {
        schedules: settings.schedules,
        ..Default::default()
    };
    cfg.collaboration.spawn = settings.spawn;
    cfg.collaboration.delegated_tools = settings.delegated_tools;
    Ok(cfg)
}

/// The state reflects the on-disk configuration plus the most recent committed
/// observation. It does not assert that a daemon is currently online.
pub fn inspect(id: Option<&str>) -> Result<Value, String> {
    let cfg = schedule_config()?;
    let rows = rows(id)?;
    project(&cfg, rows, id)
}

fn completion(row: &Record, attempt: u64) -> Option<Value> {
    let reason = row.completion(attempt)?;
    if let Some(team) = &row.team {
        let report = if row.attempts == attempt {
            team.report()
        } else {
            team.previous_completion(attempt)?.1
        };
        let mut result =
            json!({"reason":reason,"report":report,"report_attempt":report.map(|_|attempt)});
        if reason == Reason::ReportFailed {
            result["fallback"] = json!(team.fallback_view(attempt));
        }
        return Some(result);
    }
    let progress = row.goal.as_ref()?.progress.as_ref();
    Some(json!({
        "reason": reason,
        "report": progress.map(|p| &p.report),
        "report_attempt": progress.map(|p| p.attempt),
    }))
}

pub(super) fn schedule_state(
    cfg: &Config,
    spec: Option<&nuo_persistence::config::Schedule>,
    record: Option<&Record>,
) -> nuo_protocol::plugin::runtime::WorkflowState {
    use nuo_protocol::plugin::runtime::WorkflowState::*;
    match (spec, record) {
        (Some(plan), Some(r)) if !r.matches(plan) => Conflict,
        (Some(plan), Some(r)) if r.human_wait().is_some() && granted(cfg, plan) => Waiting,
        (_, Some(r)) if r.running() => Running,
        (None, _) => Archived,
        (Some(plan), _) if !plan.enabled => Paused,
        (Some(plan), _) if !granted(cfg, plan) => Blocked,
        (Some(plan), Some(r)) if r.finished(plan) => Finished,
        (Some(plan), _) if plan.event_driven() => Watching,
        (Some(_), Some(_)) => Waiting,
        (Some(_), None) => Pending,
    }
}

pub(super) fn project(
    cfg: &Config,
    rows: Vec<(String, String)>,
    id: Option<&str>,
) -> Result<Value, String> {
    let mut records = BTreeMap::new();
    for (key, raw) in rows {
        let Some(name) = key.strip_prefix(PREFIX) else {
            continue;
        };
        if id.is_some_and(|id| id != name) {
            continue;
        }
        records.insert(name.to_owned(), Some(Record::parse(&key, &raw)?));
    }
    for plan in &cfg.schedules {
        if id.is_none_or(|id| id == plan.id) {
            records.entry(plan.id.clone()).or_default();
        }
    }
    let mut out = vec![];
    for (name, row) in records {
        let spec = cfg.schedules.iter().find(|p| p.id == name);
        let record = row.as_ref();
        let state = schedule_state(cfg, spec, record).label();
        let mut item = json!({
            "id":name, "state":state,
            "session":record.map(|r|&r.session).or_else(||spec.map(|s|&s.session)),
            "role":record.map(|r|&r.role).or_else(||spec.map(|s|&s.role)),
            "every_secs":record.map(|r|r.every_secs).unwrap_or_else(|| spec.and_then(|s|s.every_secs)),
            "max_runs":record.and_then(|r|r.goal.as_ref()).map(|g|g.max_runs).or_else(||spec.and_then(|s|s.max_runs)),
            "on_event":record.map(|r|r.on_event.as_ref()).unwrap_or_else(||spec.and_then(|p|p.on_event.as_ref())),
            "on_change":record.map(|r|r.on_change.as_ref()).unwrap_or_else(||spec.and_then(|p|p.on_change.as_ref())),
            "remembered":record.and_then(|r|r.memory.as_ref()).map_or(0,|m|m.len()),
            "last_change":record.and_then(|r|r.latest_change.as_ref()).map(|u|u.attempt),
            "cooldown_until":record.filter(|_|state=="watching").and_then(|r|r.due(spec?)),
            "attempts":record.map_or(0,|r|r.attempts),
            "next_due":match (spec,record) {
                (Some(s),Some(r)) if state=="waiting" => r.due(s),
                (Some(s),None) if state=="pending" => s.at,
                _=> None,
            },
            "active":record.and_then(|r|r.active.as_ref()),
            "last_outcome":record.and_then(|r|r.history.front()).map(|h|h.outcome)
        });
        if let (Some(plan), Some(r)) = (spec, record)
            && matches!(state, "waiting" | "watching")
            && let Some(until) = r.backoff_until(plan)
            && until > jiff::Timestamp::now()
        {
            item["backoff_until"] = json!(until);
        }
        if let Some(r) = record
            && let Some(goal) = &r.goal
        {
            item["goal"] = json!({
                "pending":r.pending(), "remaining":u64::from(goal.max_runs).saturating_sub(r.attempts),
                "completion":goal.completion.map(|reason| json!({"reason":reason})),
            });
            if id.is_some() {
                item["goal"]["policy"] = json!(goal.policy);
                item["goal"]["completion"] = json!(completion(r, r.attempts));
                if goal.completion.is_none() {
                    item["goal"]["progress"] = json!(goal.progress);
                }
            }
        } else if record.is_none()
            && let Some(plan) = spec
            && let Some(goal) = &plan.goal
        {
            item["goal"] = json!({"pending":null, "remaining":plan.max_runs, "completion":null});
            if id.is_some() {
                item["goal"]["policy"] = json!(goal);
            }
        }
        if id.is_some() {
            if let Some(app) = record.and_then(|r| r.app.as_ref()) {
                item["app"] = json!(app);
                if let Some(fields) = item["app"].as_object_mut() {
                    // Present just the operator question. Saved host receipts,
                    // verifier data and prior answers remain private.
                    fields.remove("suspension");
                    if let Some(wait) = record.and_then(Record::human_wait) {
                        fields.insert("wait".into(), json!(wait));
                    }
                }
            }
            item["history"] = match record {
                Some(r) => json!(&r.history),
                None => json!([]),
            };
            item["latest_change"] = json!(record.and_then(|r| r.latest_change.as_ref()));
        }
        if let Some(r) = record
            && let Some(team) = &r.team
        {
            team.project(&mut item, id.is_some(), r.every_secs);
            if id.is_some() {
                item["team"]["completion"] = json!(completion(r, r.attempts));
            }
        } else if record.is_none()
            && let Some(plan) = spec
            && let Some(team) = &plan.team
        {
            item["team"] = json!({"remaining":plan.max_runs,"completion":null});
            if id.is_some() {
                item["team"]["policy"] = json!(team);
                if team.strategy.is_some()
                    && let Some(initial) = super::team::State::new(plan, jiff::Timestamp::now())
                {
                    initial.project(&mut item, true, plan.every_secs);
                }
            }
        }
        if id.is_some() {
            return Ok(item);
        }
        out.push(item);
    }
    if let Some(id) = id {
        return Err(format!("unknown schedule '{id}'"));
    }
    Ok(Value::Array(out))
}

pub(super) fn rows(id: Option<&str>) -> Result<Vec<(String, String)>, String> {
    let prefix = format!("{PREFIX}{}", id.unwrap_or_default());
    nuo_persistence::db::read_local_kv_prefix(&nuo_host::paths::get(), &prefix)
}

pub(super) fn stored_record(id: &str) -> Result<Option<Record>, String> {
    let key = format!("{PREFIX}{id}");
    rows(Some(id))?
        .into_iter()
        .find(|(k, _)| k == &key)
        .map(|(_, raw)| Record::parse(&key, &raw))
        .transpose()
}

fn record(id: &str) -> Result<Record, String> {
    stored_record(id)?.ok_or_else(|| "unknown schedule".to_owned())
}

// Hold the same guard as the daemon from configuration and ledger lookup
// through the decision. Pausing a plan leaves owner controls available.
fn owner_context(
    id: &str,
    command: &str,
    initial_preview: bool,
) -> Result<(signals::Ballot, Record, Config), String> {
    let ballot = signals::ballot(id)?;
    let cfg = schedule_config()?;
    let plan = cfg
        .schedules
        .iter()
        .find(|s| s.id == id)
        .ok_or_else(|| format!("schedule {command} requires a configured schedule"))?;
    // The owner can inspect the initial portfolio before enabling a plan.
    // An initial preview cannot accept a decision or write a schedule row.
    let row = match stored_record(id)? {
        Some(row) => row,
        None if initial_preview && plan.team.as_ref().is_some_and(|t| t.strategy.is_some()) => {
            Record::new(plan, jiff::Timestamp::now())
        }
        None => return Err("unknown schedule".into()),
    };
    if !row.matches(plan) {
        return Err("schedule configuration conflicts with the recorded plan".into());
    }
    Ok((ballot, row, cfg))
}

/// Read-only migration checkpoint. The ballot stays locked while the
/// validated ledger and the separate acknowledgement are projected.
/// No data from this owner-only command is deserialized by an application.
pub fn snapshot(id: &str) -> Result<Value, String> {
    let (ballot, row, cfg) = owner_context(id, "snapshot", false)?;
    let plan = cfg
        .schedules
        .iter()
        .find(|plan| plan.id == id)
        .ok_or("missing plan")?;
    if plan.enabled || row.running() {
        return Err("pause the schedule and wait for pending work to settle".into());
    }
    let acknowledged = signals::read_ack(id)?;
    let snapshot = json!({
        "format":"nuo.schedule.snapshot/1","plan":plan,"ledger":row,
        "acknowledged_through":acknowledged,
        "committed":row.team.as_ref().map(|team|team.committed_policy()),
        "decisions":{"roster":ballot.votes(),"feedback":ballot.ratings(),"agenda":ballot.agenda(),
                     "strategy":ballot.strategy(),"evaluations":ballot.verdicts()}
    });
    if !schedule_config()?.schedules.contains(plan)
        || acknowledged != signals::read_ack(id)?
        || snapshot["ledger"] != serde_json::to_value(record(id)?).map_err(|e| e.to_string())?
    {
        return Err("schedule changed during snapshot".into());
    }
    Ok(snapshot)
}

/// Inspect or vote on an exact proposal in the current plan.
pub fn review(id: &str, action: Option<(&str, &str)>) -> Result<Value, String> {
    let request = action
        .map(|(op, reference)| signals::Vote::request(op, reference))
        .transpose()?;
    let (mut ballot, row, _) = owner_context(id, "review", false)?;
    let mut votes = ballot.votes().clone();
    let result = row.governance_review_with_ratings(&mut votes, request, ballot.ratings())?;
    if request.is_some() {
        ballot.save(votes)?;
    }
    Ok(result)
}

/// List current references or rate one exact finding by reference and label.
pub fn feedback(id: &str, action: Option<(&str, &str)>) -> Result<Value, String> {
    let request = action
        .map(|(reference, label)| signals::Rating::request(reference, label))
        .transpose()?;
    let (mut ballot, row, _) = owner_context(id, "feedback", false)?;
    let mut ratings: signals::Ratings = ballot.ratings().clone();
    let result = row.learning_feedback(&mut ratings, request)?;
    if request.is_some() {
        ballot.save_ratings(ratings)?;
    }
    Ok(result)
}

/// Inspect the patrol agenda or decide on one exact reference.
pub fn agenda(id: &str, action: Option<(&str, &str)>) -> Result<Value, String> {
    let request = action
        .map(|(reference, label)| signals::AgendaAction::request(reference, label))
        .transpose()?;
    let (mut ballot, row, cfg) = owner_context(id, "agenda", request.is_none())?;
    let mut decisions = Decisions::from(&ballot);
    let mut result = row.agenda_review_with(&mut decisions, request)?;
    if result["items"]
        .as_array()
        .is_some_and(|items| !items.is_empty())
    {
        row.agenda_comparison(&cfg, &mut result, record);
    }
    if request.is_some() {
        ballot.save_agenda(decisions.agenda)?;
    }
    Ok(result)
}

/// Preview the active strategy or decide on its single proposed revision.
pub fn strategy(id: &str, action: Option<(&str, &str)>) -> Result<Value, String> {
    let (mut ballot, row, _) = owner_context(id, "strategy", action.is_none())?;
    let mut decisions = Decisions::from(&ballot);
    let request = match action {
        Some((reference, label @ ("helpful" | "mistake" | "unrate"))) => {
            let verdict = match label {
                "helpful" => Some(signals::Verdict::Helpful),
                "mistake" => Some(signals::Verdict::Mistake),
                _ => None,
            };
            row.rate_revision(&mut decisions.verdicts, reference, verdict)?;
            None
        }
        Some((reference, label)) => Some(signals::StrategyAction::request(reference, label)?),
        None => None,
    };
    let result = row.strategy_review(&mut decisions, request)?;
    if request.is_some() {
        ballot.save_strategy(decisions.strategy)?;
    } else if action.is_some() {
        ballot.save_verdicts(decisions.verdicts)?;
    }
    Ok(result)
}

/// Publish a local signal without opening a writer or contacting a model.
pub fn emit(topic: &str, event_id: &str) -> Result<Value, String> {
    let settings = ScheduleSettings::read(&Config::server_config_file_path())?;
    if !settings
        .schedules
        .iter()
        .any(|p| p.on_event.as_deref() == Some(topic))
    {
        return Err("no schedule subscribes to this topic".into());
    }
    signals::emit(topic, event_id)
}

pub(super) fn inbox_item(row: &Record, alert: &Update) -> Value {
    let mut item = json!({
        "id":row.id,"session":row.session,"attempt":alert.attempt,
        "at":alert.at,"findings":alert.findings
    });
    if let Some(report) = completion(row, alert.attempt) {
        item["completion"] = report;
    }
    item
}

/// An owner's retained alerts remain accessible after a plan is archived.
pub fn inbox() -> Result<Value, String> {
    let mut messages = Vec::new();
    for (key, raw) in rows(None)? {
        let row = Record::parse(&key, &raw)?;
        if row.alerts.is_empty() {
            continue;
        }
        let ack = signals::read_ack(&row.id)?;
        for alert in row.alerts.iter().filter(|a| a.attempt > ack) {
            messages.push((alert.at, inbox_item(&row, alert)));
        }
    }
    messages.sort_by_key(|(at, _)| std::cmp::Reverse(*at));
    Ok(Value::Array(
        messages.into_iter().map(|(_, notice)| notice).collect(),
    ))
}

/// Only acknowledge a real alert. An old reader cannot hide a newer one.
pub fn acknowledge(id: &str, attempt: u64) -> Result<Value, String> {
    let row = record(id)?;
    if !row.alerts.iter().any(|alert| alert.attempt == attempt) {
        return Err("expected an existing retained alert attempt".into());
    }
    signals::acknowledge(id, attempt)?;
    Ok(json!({"id":id,"acknowledged_through":signals::read_ack(id)?}))
}
