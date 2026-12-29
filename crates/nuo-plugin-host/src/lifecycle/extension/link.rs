//! Resolve logical references in a private, digest-verified snapshot.
//! Admission remains a separate decision for each installed artifact.
use super::*;

fn resolve(kind: Kind, local: &str, internal: &[String], owner: &MemberOrigin) -> Result<Package> {
    let expected = internal.iter().any(|n| n == local).then(|| MemberOrigin {
        member: local.into(),
        ..owner.clone()
    });
    let id = expected
        .as_ref()
        .map_or_else(|| local.to_owned(), MemberOrigin::runtime_id);
    let pkg = inspect(&root(kind).join(&id), kind, &id)
        .map_err(|e| format!("required {} {local} ({id}): {e}", kind.as_str()))?;
    if expected.is_some() && origin(&pkg)? != expected {
        return Err(format!("wrong origin for {local}"));
    }
    Ok(pkg)
}

pub(super) fn prepare(
    path: &Path,
    group: &str,
    owner: &MemberOrigin,
    contract: &ExtensionContract,
) -> Result<PathBuf> {
    let kind = package_kind(path)?;
    let file = path.join(match kind {
        Some(k) => manifest_name(path, k)?,
        None => "plugin.toml",
    });
    let mut spec: Value =
        toml::from_str(&fs::read_to_string(&file).map_err(error)?).map_err(error)?;
    let id = owner.runtime_id();
    if kind.is_some() {
        spec["id"] = json!(id);
    }
    match kind {
        Some(Kind::Agent) => {
            let mut tools = std::collections::BTreeMap::new();
            if let Some(deps) = spec
                .pointer_mut("/dependencies/tools")
                .and_then(Value::as_array_mut)
            {
                for dep in deps {
                    let local = dep.as_str().ok_or("invalid tool dependency")?.to_owned();
                    let pkg = resolve(Kind::Tool, &local, &contract.provides.tools, owner)?;
                    *dep = json!(pkg.id);
                    tools.insert(local, pkg);
                }
            }
            let member = format!("{group}/{}", owner.member);
            if let Some(bindings) = contract.bindings.get(&member) {
                for (name, binding) in &bindings.tools {
                    let pkg = tools
                        .get(&binding.package)
                        .ok_or("missing tool dependency")?;
                    pkg.check_binding(name, binding, contract.delegation.get(&member))?;
                    spec["bindings"]["tools"][name]["package"] = json!(pkg.id);
                }
            }
            // A local reader is indexed by the activated package ID and tool
            // name. Resolve it through the same verified dependencies as bindings.
            if let Some(producers) = spec
                .pointer_mut("/retrieval/producers")
                .and_then(Value::as_array_mut)
            {
                for producer in producers {
                    let source = producer.as_str().ok_or("invalid retrieval producer")?;
                    if let Some((package, name)) = source.split_once('/') {
                        let pkg = tools.get(package).ok_or("missing retrieval dependency")?;
                        *producer = json!(format!("{}/{name}", pkg.id));
                    }
                }
            }
        }
        None => {
            let mut bindings = std::collections::BTreeMap::new();
            let manifest: nuo_protocol::plugin::bundle::BundleManifest =
                serde_json::from_value(spec.clone()).map_err(error)?;
            for agent in manifest.orchestration.agents {
                if !contract.provides.agents.contains(&agent)
                    && nuo_protocol::SpawnCatalog::builtins().get(&agent).is_some()
                {
                    continue;
                }
                let pkg = resolve(Kind::Agent, &agent, &contract.provides.agents, owner)?;
                if pkg.id != agent {
                    bindings.insert(agent, pkg.id);
                }
            }
            spec["origin"] = json!(owner);
            spec["agent_bindings"] = json!(bindings);
        }
        _ => {}
    }
    fs::write(file, toml::to_string(&spec).map_err(error)?).map_err(error)?;
    if kind.is_none() {
        return Ok(path.into());
    }
    let selected = path
        .parent()
        .ok_or("missing staging directory")?
        .parent()
        .ok_or("missing staging root")?
        .join("selected");
    fs::create_dir(&selected).map_err(error)?;
    let target = selected.join(id);
    fs::rename(path, &target).map_err(error)?;
    Ok(target)
}
