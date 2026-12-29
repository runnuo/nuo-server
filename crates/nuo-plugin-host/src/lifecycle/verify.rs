//! Exercise the published package in isolation. Never consult the running
//! daemon, load native tools or write into the source or release tree.
use super::*;
use nuo_app_sdk::{Action, Event};
use nuo_protocol::{
    AgentDefinitionManifest, BuiltinTool, CapabilityScope, spawn::is_workflow_tool_name,
};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Default)]
pub struct Inputs<'a> {
    pub dependencies: Vec<&'a Path>,
    pub artifact: Option<&'a Path>,
    pub cases: Option<&'a Path>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Case {
    name: String,
    workflow: String,
    event: Event,
    expect: Action,
}

pub fn run(source: &Path, inputs: Inputs<'_>) -> Value {
    let mut report = json!({"ok":false,"host":env!("CARGO_PKG_VERSION"),"errors":[]});
    let mut errors = Vec::new();
    if let Err(message) = verify(source, inputs, &mut report, &mut errors) {
        errors.push(json!({"stage":"package","message":message}));
    }
    report["ok"] = json!(errors.is_empty());
    report["errors"] = json!(errors);
    report
}

fn verify(
    source: &Path,
    inputs: Inputs<'_>,
    report: &mut Value,
    errors: &mut Vec<Value>,
) -> Result<()> {
    let stage = tempfile::tempdir().map_err(error)?;
    let receipt: Value = serde_json::from_str(&pack(source, Some(stage.path()))?).map_err(error)?;
    let id = receipt["id"].as_str().ok_or("missing package ID")?;
    let root = stage.path().join(id);
    let checked: Value = serde_json::from_str(&pack(&root, None)?).map_err(error)?;
    if checked != receipt {
        return Err("published package differs from source".into());
    }
    let contract = ExtensionContract::deserialize(&receipt).map_err(error)?;
    let mixed = receipt["kind"] == "extension";
    report["package"] = receipt;
    if let Some(path) = inputs.artifact {
        match compare(&root, path) {
            Ok(()) => report["artifact"] = json!("matched"),
            Err(message) => errors.push(json!({"stage":"artifact","message":message})),
        }
    }
    let mut tools = BTreeMap::new();
    let mut agents = BTreeMap::new();
    for path in inputs.dependencies {
        match dependency(path) {
            Ok(pkg) => {
                let packages = if pkg.kind == Kind::Tool {
                    &mut tools
                } else {
                    &mut agents
                };
                let key = pkg.id.clone();
                if let std::collections::btree_map::Entry::Vacant(slot) =
                    packages.entry(key.clone())
                {
                    slot.insert(pkg);
                } else {
                    errors.push(json!({"stage":"dependency","message":format!("duplicate {} {key}",pkg.kind.as_str())}));
                }
            }
            Err(message) => {
                errors.push(json!({"stage":"dependency","path":path,"message":message}))
            }
        }
    }
    let mut required = BTreeSet::from_iter(contract.dependencies.tools.iter().cloned());
    let mut bindings = contract.bindings;
    let mut delegation = contract.delegation;
    let builtins = nuo_protocol::SpawnCatalog::builtins();
    let mut definitions = BTreeMap::new();
    for id in &contract.dependencies.agents {
        if let Some(profile) = builtins.get(id) {
            if !profile.supports_schedule() {
                errors.push(json!({"stage":"dependency","message":format!(
                    "built-in agent '{id}' is not eligible for read-only workflows"
                )}));
            }
            report["resolved"]["agents"][id] = json!("builtin");
            continue;
        }
        if let Some(agent) = agents.remove(id) {
            let deps = agent.contract()?;
            required.extend(deps.dependencies.tools);
            bindings.extend(deps.bindings);
            delegation.extend(deps.delegation);
            definitions.insert(
                id.clone(),
                AgentDefinitionManifest::deserialize(&agent.manifest).map_err(error)?,
            );
            report["resolved"]["agents"][id] = json!(agent.digest);
        } else {
            errors.push(json!({"stage":"dependency","message":format!("missing agent {id}, supply --dependency DIR")}));
        }
    }
    for id in agents.keys() {
        errors.push(json!({"stage":"dependency","message":format!("unused agent {id}")}));
    }
    for id in tools.keys().filter(|id| !required.contains(*id)) {
        errors.push(json!({"stage":"dependency","message":format!("unused tool {id}")}));
    }
    for id in required {
        if let Some(pkg) = tools.get(&id) {
            report["resolved"]["tools"][&id] = json!(pkg.digest);
        } else {
            errors.push(json!({"stage":"dependency","message":format!("missing tool {id}, supply --dependency DIR")}));
        }
    }
    if mixed {
        for id in &contract.provides.tools {
            if tools.contains_key(id) {
                return Err(format!("dependency shadows internal tool {id}"));
            }
            tools.insert(
                id.clone(),
                inspect(&root.join("tools").join(id), Kind::Tool, id)?,
            );
        }
    }
    for id in &contract.provides.agents {
        let dir = if mixed || !contract.provides.workflows.is_empty() {
            let members = if root.join("agents").is_dir() {
                "agents"
            } else {
                "roles"
            };
            root.join(members).join(id)
        } else {
            root.clone()
        };
        let agent = roles::load_plugin_package(&dir, id)?;
        definitions.insert(id.clone(), agent.manifest);
    }
    for (member, selection) in bindings {
        for (name, binding) in selection.tools {
            let Some(pkg) = tools.get(&binding.package) else {
                continue;
            };
            if let Err(message) = pkg.check_binding(&name, &binding, delegation.get(&member)) {
                errors.push(json!({"stage":"binding","member":member,"message":message}));
            }
        }
    }
    if let Some(file) = inputs.cases {
        let dir = if mixed { root.join("workflows") } else { root };
        match exercise(
            file,
            &dir,
            mixed,
            &contract.provides.workflows,
            &definitions,
            errors,
        ) {
            Ok(count) => report["cases"] = json!(count),
            Err(message) => errors.push(json!({"stage":"cases","message":message})),
        }
    }
    Ok(())
}

fn dependency(path: &Path) -> Result<Package> {
    let kind = package_kind(path)?
        .filter(|k| *k != Kind::Provider)
        .ok_or("expected agent or tool package")?;
    let id = path
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or("invalid dependency directory")?;
    let (pkg, _) = inspect_source(path, kind, id)?;
    Ok(pkg)
}

fn same_bytes(expected: &Path, actual: &Path) -> Result<bool> {
    let mut source = fs::File::open(expected).map_err(error)?;
    let mut release = fs::File::open(actual).map_err(error)?;
    let mut left = [0; 16384];
    let mut right = [0; 16384];
    loop {
        let n = source.read(&mut left).map_err(error)?;
        if n == 0 {
            return Ok(release.read(&mut right).map_err(error)? == 0);
        }
        release.read_exact(&mut right[..n]).map_err(error)?;
        if left[..n] != right[..n] {
            return Ok(false);
        }
    }
}

fn compare(expected: &Path, actual: &Path) -> Result<()> {
    extension::directory(actual)?;
    let mut names = BTreeSet::new();
    for entry in fs::read_dir(expected).map_err(error)? {
        let entry = entry.map_err(error)?;
        let path = actual.join(entry.file_name());
        names.insert(entry.file_name());
        let meta = path
            .symlink_metadata()
            .map_err(|e| format!("{}: {e}", path.display()))?;
        if entry.file_type().map_err(error)?.is_dir() {
            compare(&entry.path(), &path)?;
        } else {
            if !meta.is_file()
                || meta.len() != entry.metadata().map_err(error)?.len()
                || !same_bytes(&entry.path(), &path)?
            {
                return Err(format!("changed artifact file {}", path.display()));
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if (meta.permissions().mode()
                    ^ entry.metadata().map_err(error)?.permissions().mode())
                    & 0o7111
                    != 0
                {
                    return Err(format!(
                        "changed executable or special mode {}",
                        path.display()
                    ));
                }
            }
        }
    }
    for entry in fs::read_dir(actual).map_err(error)? {
        let entry = entry.map_err(error)?;
        if !names.contains(&entry.file_name()) {
            return Err(format!(
                "unexpected artifact entry {}",
                entry.path().display()
            ));
        }
    }
    Ok(())
}

// Only prove incompatibility with a declaration. A matching declaration
// still requires owner grants, admission and effect checks at dispatch.
fn check_declared_tool(
    definitions: &BTreeMap<String, AgentDefinitionManifest>,
    role: &str,
    tool: &str,
) -> Result<()> {
    if let Some(agent) = definitions.get(role) {
        if let Some(builtin) = BuiltinTool::from_name(tool) {
            if !CapabilityScope::from_allowlist(&agent.capabilities.tools).admits_builtin(builtin) {
                return Err(format!(
                    "agent '{role}' does not declare '{tool}' in [capabilities].tools"
                ));
            }
        } else if !agent.delegation.tools.iter().any(|name| name == tool) {
            return Err(format!(
                "agent '{role}' does not declare '{tool}' in [delegation].tools"
            ));
        }
    } else if let Some(preset) = nuo_protocol::SubAgentProfile::find(role)
        && !preset.tool_policy.scope().admits(tool)
    {
        return Err(format!(
            "built-in agent '{role}' cannot delegate tool '{tool}'"
        ));
    }
    Ok(())
}

fn exercise(
    file: &Path,
    dir: &Path,
    mixed: bool,
    ids: &[String],
    definitions: &BTreeMap<String, AgentDefinitionManifest>,
    errors: &mut Vec<Value>,
) -> Result<usize> {
    let meta = file.symlink_metadata().map_err(error)?;
    if !meta.is_file() || meta.len() > 2 * 1024 * 1024 {
        return Err("expected a regular cases file up to 2 MiB".into());
    }
    let cases: Vec<Case> =
        serde_json::from_slice(&fs::read(file).map_err(error)?).map_err(error)?;
    if !(1..=64).contains(&cases.len()) {
        return Err("expected 1 to 64 cases".into());
    }
    let mut names = BTreeSet::new();
    let mut loaded = BTreeMap::new();
    for case in &cases {
        if !ids.contains(&case.workflow) {
            return Err(format!("unknown workflow {}", case.workflow));
        }
        if case.name.trim().is_empty() || !names.insert(&case.name) {
            return Err("expected unique nonempty case names".into());
        }
        let package = match loaded.entry(case.workflow.clone()) {
            std::collections::btree_map::Entry::Occupied(e) => e.into_mut(),
            std::collections::btree_map::Entry::Vacant(e) => {
                let path = if mixed {
                    dir.join(&case.workflow)
                } else {
                    dir.to_owned()
                };
                e.insert(crate::app::Package::from_directory(&path)?)
            }
        };
        let outcome = package.decide(&case.event).and_then(|action| {
            nuo_app_sdk::validate_action(
                &action,
                &package.manifest.roles,
                &case.event,
                is_workflow_tool_name,
            )?;
            if let Action::Tool { role, tool, .. } = &action {
                check_declared_tool(definitions, role, tool)?;
            }
            for receipt in &case.event.results {
                if receipt.ok == Some(true)
                    && let Some(tool) = &receipt.tool
                {
                    check_declared_tool(definitions, &receipt.role, tool)?;
                }
            }
            let actual = json!(action);
            let expected = json!(case.expect);
            if actual != expected {
                let field = [
                    "action",
                    "role",
                    "runs",
                    "prompt",
                    "url",
                    "success",
                    "state",
                    "report",
                    "findings",
                    "tool",
                    "arguments",
                    "header",
                    "options",
                    "structured_report",
                ]
                .iter()
                .find(|key| actual[**key] != expected[**key])
                .unwrap_or(&"output");
                return Err(format!("action differs at {field}"));
            }
            Ok(())
        });
        if let Err(message) = outcome {
            errors.push(
                json!({"stage":"case","workflow":case.workflow,"name":case.name,"message":message}),
            );
        }
    }
    for id in ids {
        if !loaded.contains_key(id) {
            errors.push(json!({"stage":"cases","message":format!("missing cases for {id}")}))
        }
    }
    Ok(cases.len())
}
