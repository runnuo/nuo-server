//! Create a manual workflow from an installed preset. No ledger or signal writes.
use super::{
    ControlHost, readiness::Checks, required_roles, revision::probe, role_granted,
    view::stored_record,
};
use nuo_host::{fsutil, workflow::EffectJournal};
use nuo_persistence::config::{Config, Schedule, ScheduleSettings};
use nuo_plugin_host::app::{Package, draft};
use nuo_protocol::{
    SpawnCatalog,
    plugin::setup::{SetupReview, WorkflowSetup},
    workflow::{
        Timestamp,
        effect::{Approval, Intent, Observation, State},
    },
};
use sha2::{Digest, Sha256};
use std::fs;
use toml_edit::{Array, DocumentMut, Item, Table};
use uuid::Uuid;

fn journal() -> EffectJournal {
    EffectJournal::new(nuo_host::paths::get().data_dir.join("workflow-approvals"))
}

fn review_id(value: &str) -> Result<Uuid, String> {
    Uuid::parse_str(value)
        .ok()
        .filter(|id| id.to_string() == value)
        .ok_or_else(|| "invalid setup approval, preview again".into())
}

fn intent(
    id: Uuid,
    request: &WorkflowSetup,
    context: impl serde::Serialize,
) -> Result<Intent, String> {
    Intent::new(id, "local-owner", "workflow-setup-v2", request, context)
}

/// A target may already contain the exact approved write when the connection
/// or process failed. Never reserve a second write to answer that question.
fn check_previous(request: &WorkflowSetup, token: &str, current: &str) -> Result<(), String> {
    let id = review_id(token)?;
    let mut original = request.clone();
    original.confirm = None;
    let requested = intent(id, &original, ())?;
    let journal = journal();
    let approval = journal.inspect(id)?;
    if !approval.same_request(&requested) {
        return Err("setup request changed, preview again".into());
    }
    let state = if let State::Uncertain { expected } = approval.state() {
        journal.reconcile(&requested, |_| {
            let digest: [u8; 32] = Sha256::digest(current.as_bytes()).into();
            Ok(if digest == expected {
                fsutil::sync_parent(&Config::server_config_file_path())
                    .map_err(|e| e.to_string())?;
                Observation::Applied(digest)
            } else {
                Observation::Unknown
            })
        })?
    } else {
        approval.state()
    };
    match state {
        State::Pending { .. } if Timestamp::now() < approval.expires_at() => Ok(()),
        State::Applied { .. } => {
            Err("setup already applied, inspect the plan before making changes".into())
        }
        State::Uncertain { .. } => {
            Err("setup outcome uncertain, inspect the configuration before proceeding".into())
        }
        _ => Err("setup approval is no longer valid, preview again".into()),
    }
}

pub(super) fn source() -> Result<String, String> {
    let path = Config::server_config_file_path();
    match fs::symlink_metadata(&path) {
        Ok(m) if m.is_file() => fs::read_to_string(path).map_err(|e| e.to_string()),
        Ok(_) => Err("expected a regular server configuration file".into()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(e.to_string()),
    }
}

fn merge(source: &str, added: &[String], defaults: &[String]) -> Result<String, String> {
    if added.is_empty() {
        return Ok(source.into());
    }
    let mut doc = source.parse::<DocumentMut>().map_err(|e| e.to_string())?;
    let table = doc
        .entry("collaboration")
        .or_insert(Item::Table(Table::new()))
        .as_table_like_mut()
        .ok_or("invalid collaboration table")?;
    let spawn = table
        .entry("spawn")
        .or_insert_with(|| toml_edit::value(defaults.iter().map(String::as_str).collect::<Array>()))
        .as_array_mut()
        .ok_or("invalid spawn policy")?;
    for name in added {
        spawn.push(name.as_str());
    }
    Ok(doc.to_string())
}

#[derive(serde::Serialize)]
struct Added<'a> {
    schedules: [&'a Schedule; 1],
}
pub(super) fn render(plan: &Schedule) -> Result<String, String> {
    toml::to_string(&Added { schedules: [plan] }).map_err(|e| e.to_string())
}

struct Candidate {
    id: Uuid,
    manifest: nuo_protocol::plugin::bundle::BundleManifest,
    request: WorkflowSetup,
    original: String,
    base: String,
    added: Vec<String>,
    cfg: Config,
}

pub(super) fn configure(
    plan: &mut Schedule,
    mut values: nuo_protocol::plugin::inputs::Values,
    manifest: &nuo_protocol::plugin::bundle::BundleManifest,
) -> Result<(), String> {
    use nuo_persistence::config::{Notify, Tracking};
    if values.is_empty() {
        return Ok(());
    }
    let policy = plan.app.as_mut().ok_or("missing workflow")?;
    if let Some(n) = values.remove("plan.human_wait_secs") {
        policy.human_wait_secs = if n == "off" {
            None
        } else {
            if manifest.orchestration.abi < 3 {
                return Err("human waits require application ABI 3 or later".into());
            }
            Some(
                n.parse::<u32>()
                    .ok()
                    .filter(|s| (1..=nuo_protocol::workflow::MAX_WAIT_SECS).contains(s))
                    .ok_or("invalid human wait duration")?,
            )
        };
    }
    if let Some(n) = values.remove("plan.max_tasks") {
        policy.max_tasks = n.parse().map_err(|_| "invalid task limit")?;
    }
    if let Some(n) = values.remove("plan.max_runs") {
        plan.max_runs = Some(n.parse().map_err(|_| "invalid run limit")?);
    }
    if let Some(n) = values.remove("plan.cooldown_secs") {
        plan.cooldown_secs = Some(n.parse().map_err(|_| "invalid cooldown")?);
    }
    if let Some(n) = values.remove("plan.max_cost_nano_usd") {
        let cost = n.parse::<u64>().map_err(|_| "invalid spending cap")?;
        if policy.max_cost_nano_usd.is_some_and(|limit| cost > limit) {
            return Err("cannot raise the preset spending cap".into());
        }
        policy.max_cost_nano_usd = Some(cost);
    }
    if let Some(level) = values.remove("plan.notify") {
        let notify = match level.as_str() {
            "off" => Notify::Off,
            "high" => Notify::High,
            "all" => Notify::All,
            _ => return Err("invalid notification policy".into()),
        };
        plan.tracking = Some(Tracking { notify });
    }
    // A policy-only edit must preserve hand-authored settings and page grants.
    if values.is_empty() {
        return Ok(());
    }
    nuo_protocol::plugin::inputs::configure(
        &manifest.inputs,
        &mut policy.settings,
        &mut policy.pages,
        values,
    )
}

fn prepare(request: WorkflowSetup) -> Result<Candidate, String> {
    let original = source()?;
    let id = if let Some(token) = &request.confirm {
        check_previous(&request, token, &original)?;
        review_id(token)?
    } else {
        Uuid::new_v4()
    };
    let previous = ScheduleSettings::parse_source(&original)?;
    let mut plan = ScheduleSettings::parse_source(&draft(
        &request.digest,
        &request.schedule,
        &request.session,
    )?)?
    .schedules
    .pop()
    .ok_or("empty preset")?;
    if previous.schedules.iter().any(|s| s.id == plan.id) || stored_record(&plan.id)?.is_some() {
        return Err("plan ID already in use or archived".into());
    }
    if plan.on_change.is_some()
        || plan
            .app
            .as_ref()
            .is_none_or(|p| !p.remote_actions.is_empty())
    {
        return Err("setup requires a private workflow without a change feed".into());
    }
    plan.enabled = true;
    plan.at = None;
    plan.every_secs = None;
    let topic = format!("manual-{}", id.simple());
    if previous
        .schedules
        .iter()
        .any(|s| s.on_event.as_ref() == Some(&topic))
        || super::signals::latest_sync(&topic)?.is_some()
    {
        return Err("signal already in use".into());
    }
    plan.on_event = Some(topic);
    if let Some(prompt) = &request.prompt {
        plan.prompt.clone_from(prompt);
    }
    let manifest = nuo_plugin_host::app::revision(&request.digest)?.manifest;
    configure(&mut plan, request.values.clone(), &manifest)?;
    plan.validate()?;
    let added: Vec<_> = required_roles(&plan)
        .filter(|r| !role_granted(previous.spawn.as_deref(), r))
        .map(str::to_owned)
        .collect();
    if previous
        .schedules
        .iter()
        .any(|s| s.enabled && required_roles(s).any(|r| added.iter().any(|a| a == r)))
    {
        return Err(
            "new grants affect another enabled schedule, review server policy separately".into(),
        );
    }
    if added
        .iter()
        .any(|name| matches!(name.as_str(), "debug" | "title"))
    {
        return Err("reserved agent".into());
    }
    let defaults: Vec<_> = SpawnCatalog::builtins()
        .names()
        .filter(|r| role_granted(None, r))
        .map(str::to_owned)
        .collect();
    let base = merge(&original, &added, &defaults)?;
    let mut settings = ScheduleSettings::parse_source(&base)?;
    let mut expected = previous.spawn;
    if !added.is_empty() {
        expected
            .get_or_insert(defaults)
            .extend(added.iter().cloned());
    }
    if settings.schedules != previous.schedules
        || settings.spawn != expected
        || settings.delegated_tools != previous.delegated_tools
        || settings.workflows != previous.workflows
    {
        return Err("unexpected configuration edit".into());
    }
    settings.schedules.push(plan);
    let mut cfg = Config {
        schedules: settings.schedules,
        ..Default::default()
    };
    cfg.collaboration.spawn = settings.spawn;
    cfg.collaboration.delegated_tools = settings.delegated_tools;
    cfg.collaboration.workflows = settings.workflows;
    Ok(Candidate {
        id,
        manifest,
        request,
        original,
        base,
        added,
        cfg,
    })
}

struct Applied {
    json: String,
    sync_grants: Option<Option<Vec<String>>>,
}

fn finish(
    mut candidate: Candidate,
    mut checks: Checks,
    apply_guard: Option<(fsutil::FileLock, tokio::sync::OwnedRwLockWriteGuard<Config>)>,
) -> Result<Applied, String> {
    let cfg = &candidate.cfg;
    let plan = cfg.schedules.last().ok_or("empty preset")?;
    let pkg = Package::open(&candidate.request.digest)?;
    let manifest = candidate.manifest;
    let trigger = manifest
        .setup_trigger()
        .ok_or("preset has no manual action")?
        .to_owned();
    let policy = plan.app.as_ref().ok_or("missing workflow")?;
    let readiness = checks.inspect(cfg, plan, policy, &manifest, &Default::default());
    let ready = readiness.permits_setup();
    let decision = probe(&pkg, plan, policy, 0, serde_json::Value::Null)?.into();
    let confirm = candidate.request.confirm.take();
    let mut review = SetupReview {
        confirm_expires_at: None,
        execution: Some(manifest.orchestration.execution()),
        max_runs: plan.max_runs.ok_or("missing run limit")?,
        max_tasks: policy.max_tasks,
        max_cost_nano_usd: policy.max_cost_nano_usd,
        request: candidate.request,
        trigger,
        plan: render(plan)?,
        added_grants: candidate.added,
        readiness,
        decision,
        confirm: None,
        applied: false,
    };
    let mut sync_grants = None;
    let id = candidate.id;
    let updated = format!("{}\n{}", candidate.base, review.plan);
    let expected = Sha256::digest(updated.as_bytes()).into();
    if confirm.is_some() {
        let (_lock, mut live) = apply_guard.ok_or("missing configuration write guard")?;
        if !ready {
            journal().revoke(id)?;
            return Err("setup review changed or blocked, preview again".into());
        }
        let operation = intent(id, &review.request, (&candidate.original, &review))?;
        let parsed = ScheduleSettings::parse_source(&updated)?;
        if parsed.schedules != candidate.cfg.schedules
            || parsed.spawn != candidate.cfg.collaboration.spawn
            || parsed.delegated_tools != candidate.cfg.collaboration.delegated_tools
            || parsed.workflows != candidate.cfg.collaboration.workflows
        {
            return Err("configuration did not round-trip".into());
        }
        if source()? != candidate.original
            || stored_record(&review.request.schedule)?.is_some()
            || super::signals::latest_sync(
                plan.on_event.as_deref().ok_or("missing manual signal")?,
            )?
            .is_some()
        {
            return Err("configuration changed, preview again".into());
        }
        journal().dispatch(&operation, expected, |_| {
            fsutil::atomic_write_bytes(&Config::server_config_file_path(), updated.as_bytes())
                .map_err(|e| e.to_string())?;
            fsutil::sync_parent(&Config::server_config_file_path()).map_err(|e| e.to_string())?;
            Ok(Sha256::digest(source()?.as_bytes()).into())
        })?;
        sync_grants = super::apply_schedule_grants(&mut live, candidate.cfg);
        review.applied = true;
    } else if ready {
        let operation = intent(id, &review.request, (&candidate.original, &review))?;
        let now = Timestamp::now();
        let expires = Timestamp::from_second(now.as_second() + 900).map_err(|e| e.to_string())?;
        journal().issue(&Approval::issue(operation, expected, now, expires)?)?;
        review.confirm = Some(id.to_string());
        review.confirm_expires_at = Some(expires);
    }
    Ok(Applied {
        json: serde_json::to_string(&review).map_err(|e| e.to_string())?,
        sync_grants,
    })
}

pub(crate) async fn setup(
    request: WorkflowSetup,
    host: &dyn ControlHost,
) -> Result<String, String> {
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
    let candidate = tokio::task::spawn_blocking(move || prepare(request))
        .await
        .map_err(|e| e.to_string())??;
    let checks = Checks::capture(host, &candidate.cfg).await?;
    let apply_guard = match lock {
        Some(lock) => Some((lock, host.schedule_config().write_owned().await)),
        None => None,
    };
    let applied = tokio::task::spawn_blocking(move || finish(candidate, checks, apply_guard))
        .await
        .map_err(|e| e.to_string())??;
    if let Some(grants) = applied.sync_grants {
        host.sync_spawn_grants(grants).await;
    }
    Ok(applied.json)
}
