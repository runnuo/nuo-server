//! Owner edits never replace a ledger, reset usage or grant an agent.
use super::{
    ControlHost, app,
    extensions::{signal_pending, snapshot},
    granted,
    ledger::{Cursor, Record},
    readiness::Checks,
    revision::probe,
    setup,
    view::{schedule_state, stored_record},
};
use jiff::Timestamp;
use nuo_host::fsutil;
use nuo_persistence::config::{Config, Schedule, ScheduleSettings};
use nuo_plugin_host::app::{Package, revision};
use nuo_protocol::plugin::{
    inputs,
    management::{Change, ChangeReview, RunSummary, WorkflowChange},
    runtime::WorkflowState,
};
use sha2::{Digest, Sha256};
use toml_edit::{DocumentMut, Table};

struct Prepared {
    original: String,
    saved: Option<Record>,
    signal: Option<(String, Option<String>)>,
    review: ChangeReview,
    updated: Option<String>,
    cfg: Config,
    index: Option<usize>,
}

// Strip source-document ordering indices from cloned tables/arrays so newly
// inserted subtables stay attached to their owning `[[schedules]]` entry.
fn clear_positions(item: &mut toml_edit::Item) {
    match item {
        toml_edit::Item::Table(table) => {
            table.set_position(None);
            for (_, child) in table.iter_mut() {
                clear_positions(child);
            }
        }
        toml_edit::Item::ArrayOfTables(array) => {
            for table in array.iter_mut() {
                table.set_position(None);
                for (_, child) in table.iter_mut() {
                    clear_positions(child);
                }
            }
        }
        _ => {}
    }
}

// Replace only changed entries in the selected schedule. Keep other plans,
// unrelated configuration and comments outside changed values intact.
fn patch(target: &mut Table, before: &Table, after: &Table) {
    for (key, _) in before.iter() {
        if !after.contains_key(key) {
            target.remove(key);
        }
    }
    for (key, value) in after.iter() {
        let old = before.get(key);
        if let (Some(dst), Some(a), Some(b)) = (
            target.get_mut(key).and_then(|v| v.as_table_mut()),
            old.and_then(|v| v.as_table()),
            value.as_table(),
        ) {
            patch(dst, a, b);
        } else if old.map(ToString::to_string) != Some(value.to_string()) {
            let mut cloned = value.clone();
            clear_positions(&mut cloned);
            target.insert(key, cloned);
        }
    }
}

fn rewrite(
    source: &str,
    index: usize,
    before: &str,
    after: Option<&str>,
) -> Result<String, String> {
    let parse = |s: &str| {
        s.parse::<DocumentMut>()
            .map_err(|_| "cannot parse schedule document")
    };
    let mut doc = parse(source)?;
    let plans = doc
        .get_mut("schedules")
        .and_then(|i| i.as_array_of_tables_mut())
        .ok_or("management requires [[schedules]] tables")?;
    if let Some(next) = after {
        let old = parse(before)?;
        let new = parse(next)?;
        patch(
            plans.get_mut(index).ok_or("missing schedule")?,
            old["schedules"][0].as_table().ok_or("invalid schedule")?,
            new["schedules"][0].as_table().ok_or("invalid schedule")?,
        );
    } else {
        plans.remove(index);
    }
    Ok(doc.to_string())
}

fn edit(plan: &mut Schedule, request: &WorkflowChange, pending: bool) -> Result<(), String> {
    let spec = plan.app.as_ref().ok_or("not a workflow")?;
    let manifest = revision(&spec.sha256)?.manifest;
    let mut values = request.values.clone();
    if let Some(prompt) = values.remove("plan.prompt") {
        plan.prompt = prompt;
    }
    if let Some(interval) = values.remove("plan.every_secs") {
        if pending
            || plan.on_change.is_some()
            || plan.at.is_some()
            || !spec.remote_actions.is_empty()
        {
            return Err(
                "automatic scheduling requires a private plan without pending events or a feed"
                    .into(),
            );
        }
        plan.on_event = None;
        plan.cooldown_secs = None;
        plan.every_secs = Some(interval.parse().map_err(|_| "invalid interval")?);
    }
    setup::configure(plan, values, &manifest)?;
    plan.validate().map_err(str::to_owned)
}

fn prepare(request: WorkflowChange) -> Result<Prepared, String> {
    use Change::*;
    let original = setup::source()?;
    let mut settings = ScheduleSettings::parse_source(&original)?;
    let id = &request.schedule;
    if !Schedule::valid_topic(id) {
        return Err("invalid plan ID".into());
    }
    let saved = stored_record(id)?;
    let row = saved.as_ref();
    let index = settings.schedules.iter().position(|p| &p.id == id);
    let mut cfg = Config {
        schedules: settings.schedules.clone(),
        ..Default::default()
    };
    cfg.collaboration.spawn = settings.spawn.clone();
    cfg.collaboration.delegated_tools = settings.delegated_tools.clone();
    let current = index.map(|i| &cfg.schedules[i]);
    let state = schedule_state(&cfg, current, row);
    if current.is_some_and(|p| p.app.is_none())
        || (current.is_none() && row.and_then(|r| r.app.as_ref()).is_none())
    {
        return Err("unknown workflow".into());
    }
    let operation = request.operation;
    let resolving = operation.is_wait();
    if operation != Edit && !resolving && !request.values.is_empty()
        || operation == View && request.confirm.is_some()
    {
        return Err("unexpected options for this operation".into());
    }
    let mut notices = vec![];
    let mut defaults = inputs::Values::new();
    let mut proposed = None;
    let mut updated = None;
    let digest = current
        .and_then(|p| p.app.as_ref().map(|a| a.sha256.clone()))
        .or_else(|| row.and_then(|r| r.app.as_ref()).map(|a| a.revision.clone()))
        .unwrap_or_default();
    let mut before = String::new();
    if current.is_none() && operation != View {
        return Err("archived workflow is read-only".into());
    }
    let signal = if matches!(operation, Edit | Resume | Archive)
        && let Some(topic) = current.and_then(|plan| plan.on_event.as_ref())
    {
        Some((topic.clone(), super::signals::latest_sync(topic)?))
    } else {
        None
    };
    let pending = match &signal {
        Some((_, token)) => Some(token.as_ref().is_some_and(|token| {
            row.is_none_or(|r| r.accepts(&super::ledger::EventId::Signal(token.clone())))
        })),
        None if operation == View => current
            .map(|p| signal_pending(p, row))
            .transpose()?
            .flatten(),
        None => None,
    };
    let runtime = snapshot(current, state, row, pending);
    let declaration = revision(&digest).ok().map(|r| r.manifest);
    if let Some(i) = index {
        let plan = &cfg.schedules[i];
        let policy = plan.app.as_ref().ok_or("missing workflow")?;
        before = setup::render(plan)?;
        if let Some(manifest) = &declaration {
            defaults = inputs::defaults(&manifest.inputs, &policy.settings).unwrap_or_default();
        }
        defaults.insert("plan.prompt".into(), plan.prompt.clone());
        if let Some(seconds) = policy.human_wait_secs {
            defaults.insert("plan.human_wait_secs".into(), seconds.to_string());
        }
        let mut followers = vec![];
        for _ in 0..cfg.schedules.len() {
            let n = followers.len();
            for other in &cfg.schedules {
                if other
                    .on_change
                    .as_ref()
                    .is_some_and(|source| source == id || followers.contains(source))
                    && !followers.contains(&other.id)
                {
                    followers.push(other.id.clone());
                }
            }
            if n == followers.len() {
                break;
            }
        }
        if !followers.is_empty() {
            notices.push(format!("Dependent plans · {}", followers.join(", ")));
        }
        if operation != View
            && operation != Pause
            && !resolving
            && (plan.enabled
                || row.is_some_and(Record::running)
                || state == WorkflowState::Conflict)
        {
            return Err("pause first and resolve active claims or ledger conflicts".into());
        }
        let next = &mut settings.schedules[i];
        match operation {
            View => {}
            Answer | SubmitForm | CancelWait => {
                if operation != CancelWait && declaration.is_none() {
                    return Err("workflow revision unavailable".into());
                }
                notices.push(if operation == SubmitForm {
                    "These fields go to the workflow and are stored locally. Further work may incur charges."
                } else if operation == Answer {
                    "Answering continues this attempt and may incur remaining authorized charges."
                } else {
                    "Cancelling ends this attempt and retains charges already incurred."
                }.into());
            }
            Pause => {
                if !plan.enabled {
                    return Err("plan already paused".into());
                }
                next.enabled = false;
                notices.push(
                    "Pause stops dispatch and may interrupt active work. Existing charges remain."
                        .into(),
                );
            }
            Resume => {
                next.enabled = true;
                if row.is_some_and(|r| r.finished(next)) {
                    return Err("run limit reached or clock finished".into());
                }
                notices.push(
                    "Resuming can immediately dispatch pending or overdue work and incur charges."
                        .into(),
                );
            }
            Edit => {
                edit(next, &request, runtime.signal_pending == Some(true))?;
                if next == plan {
                    return Err("no changes".into());
                }
                if row.is_some_and(|r| !r.matches(next)) {
                    return Err("clock or tracking identity changed, create a new plan".into());
                }
                notices.push(
                    "The edited plan remains paused. History and lifetime usage are retained."
                        .into(),
                );
            }
            Archive => {
                if !followers.is_empty() {
                    return Err("remove dependent plans before archiving".into());
                }
                notices.push(if row.is_some(){"Remove the schedule. Retain the ledger and costs. Server grants remain."}else{"Remove this unused schedule. There is no ledger to retain. Server grants remain."}.into());
            }
        }
        if matches!(operation, Edit | Resume) {
            let spec = next.app.as_ref().ok_or("missing workflow")?;
            if next.every_secs.is_some() {
                let cap = spec
                    .max_cost_nano_usd
                    .ok_or("automatic runs require plan.max_cost_nano_usd")?;
                notices.push(format!("Automatic runs every {} seconds · lifetime limit {cap} nano-USD · first run may start immediately on resume",next.every_secs.unwrap_or_default()));
            }
            let pkg = Package::open(&digest)?;
            if !app::authorized_package(next, spec, &pkg.manifest) {
                return Err("workflow agents do not match".into());
            }
            let checkpoint = row
                .and_then(|r| r.app.as_ref())
                .map_or(serde_json::Value::Null, |a| a.state.clone());
            let decision = probe(&pkg, next, spec, runtime.attempts, checkpoint)
                .map_err(|e| format!("{e}. Check inputs and task budget or create a fresh plan"))?;
            notices.push(format!("Checkpoint probe · {decision}"));
        }
        if operation != View && !resolving {
            if operation == Archive {
                settings.schedules.remove(i);
            } else {
                proposed = Some(setup::render(next)?);
            }
            let text = rewrite(&original, i, &before, proposed.as_deref())?;
            if ScheduleSettings::parse_source(&text)? != settings {
                return Err("unexpected configuration change".into());
            }
            updated = Some(text);
            cfg.schedules = settings.schedules;
        }
    }
    let history = row
        .into_iter()
        .flat_map(|r| r.history.iter())
        .map(|h| RunSummary {
            attempt: h.attempt.number,
            started: h.attempt.started,
            finished: h.finished,
            outcome: h.outcome,
            changes: h.changed,
            report: (operation == View).then(|| h.detail.clone()),
            truncated: h.truncated,
            structured: (operation == View).then(|| h.structured.clone()).flatten(),
        })
        .collect();
    let (retention, latest_diff) = if operation == View {
        let (retention, diff, archive_notices) = super::history::view_summary(id, row)?;
        notices.extend(archive_notices);
        (Some(retention), diff)
    } else {
        (None, None)
    };
    let review = ChangeReview {
        wait: row.and_then(Record::human_wait).cloned(),
        execution: declaration.map(|m| m.orchestration.execution()),
        request,
        digest,
        current: before,
        proposed,
        defaults,
        runtime,
        history,
        retention,
        latest_diff,
        notices,
        confirm: None,
        applied: false,
    };
    if resolving {
        let plan = &cfg.schedules[index.ok_or("missing workflow plan")?];
        resolve(
            &review,
            row.ok_or("no workflow run")?,
            &cfg,
            plan,
            Timestamp::now(),
        )?;
    }
    Ok(Prepared {
        original,
        saved,
        signal,
        review,
        updated,
        cfg,
        index,
    })
}

fn check(mut p: Prepared, mut checks: Checks) -> Result<Prepared, String> {
    let r = &mut p.review;
    let operation = r.request.operation;
    if matches!(operation, Change::Resume | Change::Edit) {
        let plan = &p.cfg.schedules[p.index.ok_or("missing schedule")?];
        let policy = plan.app.as_ref().ok_or("missing workflow")?;
        let manifest = revision(&r.digest)?.manifest;
        let readiness = checks.inspect(&p.cfg, plan, policy, &manifest, &r.runtime.usage);
        if operation == Change::Resume && (!granted(&p.cfg, plan) || readiness.needs_attention()) {
            return Err(format!(
                "resolve prerequisites before resume · {}",
                readiness.details().join(" ")
            ));
        }
        r.runtime.readiness = Some(readiness);
    }
    if operation != Change::View {
        let submitted = r.request.confirm.take();
        let bytes = serde_json::to_vec(&(
            "workflow-management-v1",
            &p.original,
            &p.saved,
            &p.signal,
            &r,
        ))
        .map_err(|e| e.to_string())?;
        let token = hex::encode(Sha256::digest(bytes));
        if let Some(given) = submitted {
            if given != token {
                return Err("review changed, preview again".into());
            }
            r.request.confirm = Some(given);
        } else {
            r.confirm = Some(token);
        }
    }
    Ok(p)
}

struct AppliedChange {
    review: ChangeReview,
    sync_grants: Option<Option<Vec<String>>>,
}

fn resolve(
    review: &ChangeReview,
    row: &Record,
    cfg: &Config,
    plan: &Schedule,
    now: Timestamp,
) -> Result<nuo_protocol::workflow::Resolution, String> {
    let request = &review.request;
    if !review.matches_wait(request) {
        return Err("invalid workflow answer or stale question".into());
    }
    if request.operation == Change::SubmitForm {
        return row.form_resolution(cfg, plan, &request.values, now);
    }
    row.wait_resolution(
        cfg,
        plan,
        request.values.get("wait").ok_or("missing question ID")?,
        request.values.get("choice").map(String::as_str),
        now,
    )
}

// The owner lock serializes configuration edits. The ledger CAS additionally
// fences a racing timeout, dispatch, second reply or recovery.
async fn apply_wait(
    mut p: Prepared,
    host: &dyn ControlHost,
    _lock: fsutil::FileLock,
) -> Result<ChangeReview, String> {
    let original = p.original;
    if !tokio::task::spawn_blocking(move || setup::source().map(|s| s == original))
        .await
        .map_err(|e| e.to_string())??
    {
        return Err("configuration changed, preview again".into());
    }
    let plan = &p.cfg.schedules[p.index.ok_or("missing schedule")?];
    let db = host.database()?;
    let mut cursor = Cursor::existing(&db, plan)
        .await?
        .ok_or("workflow ledger missing")?;
    if serde_json::to_value(&cursor.record).map_err(|e| e.to_string())?
        != serde_json::to_value(&p.saved).map_err(|e| e.to_string())?
    {
        return Err("workflow changed, preview again".into());
    }
    if matches!(
        p.review.request.operation,
        Change::Answer | Change::SubmitForm
    ) && !nuo_plugin_host::app::present(&p.review.digest).await
    {
        return Err("workflow revision unavailable".into());
    }
    let cfg = host.schedule_config().read_owned().await;
    let now = Timestamp::now();
    let answer = resolve(&p.review, &cursor.record, &cfg, plan, now)?;
    cursor.record.resolve_wait(answer, now)?;
    cursor.commit(&db).await?;
    let state = schedule_state(&cfg, Some(plan), Some(&cursor.record));
    p.review.runtime = snapshot(Some(plan), state, Some(&cursor.record), None);
    p.review.request.confirm = None;
    p.review.applied = true;
    p.review.wait = None;
    Ok(p.review)
}

fn apply(
    mut p: Prepared,
    _lock: fsutil::FileLock,
    mut live: tokio::sync::OwnedRwLockWriteGuard<Config>,
) -> Result<AppliedChange, String> {
    if let Some((topic, token)) = &p.signal
        && super::signals::latest_sync(topic)? != *token
    {
        return Err("signal changed, preview again".into());
    }
    let row = stored_record(&p.review.request.schedule)?;
    if setup::source()? != p.original
        || serde_json::to_value(&row).map_err(|e| e.to_string())?
            != serde_json::to_value(&p.saved).map_err(|e| e.to_string())?
    {
        return Err("configuration or run changed, preview again".into());
    }
    let updated = p.updated.ok_or("missing proposed configuration")?;
    fsutil::atomic_write_bytes(&Config::server_config_file_path(), updated.as_bytes())
        .map_err(|e| e.to_string())?;
    let sync_grants = super::apply_schedule_grants(&mut live, p.cfg);
    p.review.request.confirm = None;
    p.review.applied = true;
    Ok(AppliedChange {
        review: p.review,
        sync_grants,
    })
}

pub(crate) async fn manage(
    request: WorkflowChange,
    host: &dyn ControlHost,
) -> Result<String, String> {
    // Acquire the cross-process writer lock before taking any live configuration guard.
    let lock = if request.confirm.is_some() {
        Some(
            tokio::task::spawn_blocking(|| {
                fsutil::FileLock::acquire(&Config::client_config_file_path())
            })
            .await
            .map_err(|e| e.to_string())?
            .map_err(|e| e.to_string())?,
        )
    } else {
        None
    };
    let p = tokio::task::spawn_blocking(move || prepare(request))
        .await
        .map_err(|e| e.to_string())??;
    let checks = Checks::capture(host, &p.cfg).await?;
    let p = tokio::task::spawn_blocking(move || check(p, checks))
        .await
        .map_err(|e| e.to_string())??;
    let review = if let Some(lock) = lock {
        if p.review.request.operation.is_wait() {
            let applied = apply_wait(p, host, lock).await?;
            return serde_json::to_string(&applied).map_err(|e| e.to_string());
        }
        let live = host.schedule_config().write_owned().await;
        let applied = tokio::task::spawn_blocking(move || apply(p, lock, live))
            .await
            .map_err(|e| e.to_string())??;
        if let Some(grants) = applied.sync_grants {
            host.sync_spawn_grants(grants).await;
        }
        applied.review
    } else {
        p.review
    };
    serde_json::to_string(&review).map_err(|e| e.to_string())
}
