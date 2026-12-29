//! Owner-only changes to an existing workflow pin. The ledger is never rewritten.
use super::{app, required_roles, role_granted, view::stored_record};
use nuo_app_sdk::Action;
use nuo_host::{fsutil, lock::ProcessLock};
use nuo_persistence::config::{AppPlan, Config, Schedule, ScheduleSettings};
use nuo_plugin_host::app::{Package, revision};
use nuo_protocol::plugin::bundle::BundleManifest;
use serde::Deserialize;
use serde_json::{Value, json};
use std::fs;

fn compatible_identity(old: &BundleManifest, new: &BundleManifest, policy: &AppPlan) -> bool {
    old.id == policy.id
        && new.id == policy.id
        && old.origin.as_ref().map(|o| &o.extension) == new.origin.as_ref().map(|o| &o.extension)
        && old.orchestration.strategy == new.orchestration.strategy
        && [old, new]
            .iter()
            .all(|m| m.orchestration.state_version == policy.state_version)
}

fn compatible(old: &BundleManifest, new: &BundleManifest, policy: &AppPlan) -> Result<(), String> {
    if !compatible_identity(old, new, policy) {
        return Err("incompatible workflow identity, strategy or state version, use a fresh plan and a plugin-specific migration".into());
    }
    if old.agent_bindings.keys().ne(new.agent_bindings.keys()) {
        return Err("internal agent set changed, review the bindings in a fresh plan".into());
    }
    for shared in &policy.remote_actions {
        let before = old.actions.iter().find(|a| &a.id == shared);
        let after = new.actions.iter().find(|a| &a.id == shared);
        if !matches!((before, after), (Some(a), Some(b)) if a.operation == b.operation) {
            return Err(format!(
                "shared action {shared} missing or changed operation"
            ));
        }
    }
    Ok(())
}

// Evaluate one bounded decision with the real checkpoint. Never fabricate
// upstream evidence, dispatch work or commit the returned state.
pub(super) fn probe(
    pkg: &Package,
    plan: &Schedule,
    policy: &AppPlan,
    attempts: u64,
    state: Value,
) -> Result<&'static str, String> {
    let event = app::cycle_event(
        plan,
        policy,
        attempts.checked_add(1).ok_or("attempt overflow")?,
        state,
        jiff::Timestamp::now().as_second(),
        None,
        pkg.manifest.abi,
    );
    let action = pkg
        .decide(&event)
        .map_err(|_| "candidate failed its decision probe")?;
    app::validate_action(&action, &pkg.manifest.roles, &event)?;
    match action {
        Action::Run { .. } => Ok("run"),
        Action::Batch { .. } => Ok("batch"),
        Action::Read { .. } => Ok("read"),
        Action::Tool { .. } => Ok("tool"),
        Action::AwaitHuman { .. } => Ok("await_human"),
        Action::AwaitForm { .. } => Ok("await_form"),
        Action::Commit { success: true, .. } => Ok("commit"),
        Action::Commit { success: false, .. } => {
            Err("candidate rejected the saved state or plan inputs".into())
        }
    }
}

// Internal agent IDs include the distribution digest. Only a binding from
// the same logical member can follow an extension upgrade.
fn rebind(old: &BundleManifest, new: &BundleManifest, role: &str) -> Result<String, String> {
    let Some((name, _)) = old.agent_bindings.iter().find(|(_, id)| *id == role) else {
        return Ok(role.to_owned());
    };
    new.agent_bindings
        .get(name)
        .cloned()
        .ok_or_else(|| format!("missing agent binding for {name}"))
}

// Until the first commit under the new pin the ledger still belongs to the
// last committed revision. Both manifests must verify during that interval.
pub(super) fn same_primary(previous: &str, role: &str, plan: &Schedule) -> bool {
    let Some(policy) = plan.app.as_ref() else {
        return false;
    };
    if previous == policy.sha256 {
        return false;
    }
    let (Ok(old), Ok(new)) = (revision(previous), revision(&policy.sha256)) else {
        return false;
    };
    let (old, new) = (old.manifest, new.manifest);
    old.origin.is_some()
        && compatible_identity(&old, &new, policy)
        && rebind(&old, &new, role).is_ok_and(|id| id == plan.role)
}

// Only replace parsed scalars. Preserve formatting and comments even when
// identical digests or runtime IDs appear in unrelated owner settings.
fn repin(source: &str, plan: &Schedule, policy: &AppPlan) -> Result<String, String> {
    #[derive(Deserialize)]
    struct File {
        schedules: Vec<Plan>,
    }
    #[derive(Deserialize)]
    struct Plan {
        id: String,
        #[serde(alias = "agent")]
        role: toml::Spanned<String>,
        app: Option<Pin>,
    }
    #[derive(Deserialize)]
    struct Pin {
        sha256: toml::Spanned<String>,
        #[serde(default)]
        delegates: Vec<toml::Spanned<String>>,
    }
    let file: File = toml::from_str(source).map_err(|_| "cannot locate workflow pin")?;
    let original = file
        .schedules
        .into_iter()
        .find(|p| p.id == plan.id)
        .ok_or("missing plan")?;
    let app = original.app.ok_or("missing workflow pin")?;
    let mut changes = vec![(app.sha256, &policy.sha256), (original.role, &plan.role)];
    changes.extend(app.delegates.into_iter().zip(&policy.delegates));
    changes.sort_by_key(|(field, _)| std::cmp::Reverse(field.span().start));
    let mut out = source.to_owned();
    for (field, value) in changes {
        if field.get_ref() != value {
            out.replace_range(
                field.span(),
                &toml::Value::String(value.clone()).to_string(),
            );
        }
    }
    Ok(out)
}

/// Preview by default. An apply holds the daemon lease and the normal
/// configuration writer lock until the atomic replacement is durable.
pub fn switch_revision(id: &str, from: &str, to: &str, apply: bool) -> Result<Value, String> {
    if from == to {
        return Err("choose a different revision".into());
    }
    let _lease = apply
        .then(|| {
            ProcessLock::acquire(&nuo_wire_server::serve_discovery::global_lock_path())
                .map_err(|e| format!("stop the daemon before applying a workflow switch ({e})"))
        })
        .transpose()?;
    let _lock = apply
        .then(|| fsutil::FileLock::acquire(&Config::client_config_file_path()))
        .transpose()
        .map_err(|e| e.to_string())?;
    let path = Config::server_config_file_path();
    if !fs::symlink_metadata(&path)
        .map_err(|e| e.to_string())?
        .is_file()
    {
        return Err("workflow switch requires a regular server.toml".into());
    }
    let source = fs::read_to_string(&path).map_err(|e| e.to_string())?;
    let mut cfg = ScheduleSettings::parse_source(&source)?;
    let plan = cfg
        .schedules
        .iter_mut()
        .find(|p| p.id == id)
        .ok_or("unknown schedule")?;
    if plan.enabled {
        return Err("pause the schedule before switching".into());
    }
    let row = stored_record(id)?;
    if row
        .as_ref()
        .is_some_and(|r| !r.matches(plan) || r.running())
    {
        return Err("resolve the schedule conflict or unfinished claim first".into());
    }
    let policy = plan.app.as_mut().ok_or("not a workflow schedule")?;
    if policy.sha256 != from {
        return Err("stale workflow pin".into());
    }
    let old = revision(from)
        .map_err(|e| format!("cannot verify current revision: {e}"))?
        .manifest;
    let new = revision(to)
        .map_err(|e| format!("cannot verify candidate revision: {e}"))?
        .manifest;
    compatible(&old, &new, policy)?;
    for role in std::iter::once(&mut plan.role).chain(&mut policy.delegates) {
        *role = rebind(&old, &new, role)?;
    }
    policy.sha256 = to.to_owned();
    let policy = plan.app.as_ref().ok_or("missing candidate policy")?;
    plan.validate()?;
    let pkg = Package::open(to)?;
    if !app::authorized_package(plan, policy, &pkg.manifest) {
        return Err("candidate requires agents outside the plan".into());
    }
    if plan.on_change.is_some() && !pkg.manifest.change_keys {
        return Err("candidate does not support change triggers".into());
    }
    let missing = required_roles(plan)
        .filter(|r| !role_granted(cfg.spawn.as_deref(), r))
        .collect::<Vec<_>>();
    if !missing.is_empty() {
        return Err(format!("missing spawn grants for {}", missing.join(", ")));
    }
    let attempts = row.as_ref().map_or(0, |r| r.attempts);
    let checkpoint = row.and_then(|r| r.app);
    let first = probe(
        &pkg,
        plan,
        policy,
        attempts,
        checkpoint.map_or(Value::Null, |a| a.state),
    )?;
    let updated = repin(&source, plan, policy)?;
    let state_version = policy.state_version;
    if ScheduleSettings::parse_source(&updated)? != cfg {
        return Err("unexpected configuration change".into());
    }
    if apply {
        if fs::read_to_string(&path).map_err(|e| e.to_string())? != source {
            return Err("configuration changed during preflight".into());
        }
        fsutil::atomic_write_bytes(&path, updated.as_bytes()).map_err(|e| e.to_string())?;
    }
    Ok(json!({
        "schedule": id, "applied": apply, "paused": true,
        "from": from, "to": to,
        "from_version": old.version, "to_version": new.version,
        "state_version": state_version, "attempts": attempts,
        "first_action": first, "agents": pkg.manifest.roles,
        "agent_bindings": new.agent_bindings,
        "rollback": {"from": to, "to": from}
    }))
}
