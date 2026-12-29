//! Only fixed, declared paths enter the revision. Never copy a source tree.
use super::*;
use nuo_persistence::config::Schedule;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Default)]
pub(super) struct Assets(BTreeMap<String, Vec<u8>>);

#[derive(Deserialize, Serialize)]
struct Preset {
    schedules: Vec<Schedule>,
}

fn preset(bytes: &[u8], m: &BundleManifest) -> Result<Schedule, String> {
    let mut doc: Preset =
        toml::from_str(std::str::from_utf8(bytes).map_err(message)?).map_err(message)?;
    if doc.schedules.len() != 1 {
        return Err("expected one schedule preset".into());
    }
    let plan = doc.schedules.remove(0);
    let app = plan.app.as_ref().ok_or("missing orchestration")?;
    if app.routing.is_some() {
        return Err("only the owner can configure workflow model routes".into());
    }
    if !app.remote_actions.is_empty()
        || plan.enabled
        || plan.session != "REPLACE_SESSION"
        || app.id != m.id
        || app.sha256 != "0".repeat(64)
        || app.state_version != m.orchestration.state_version
        || (plan.on_change.is_some() && !m.orchestration.change_keys)
        || !m
            .orchestration
            .agents
            .iter()
            .all(|r| r == &plan.role || app.delegates.contains(r))
        || !std::iter::once(&plan.role)
            .chain(&app.delegates)
            .all(|r| m.orchestration.agents.contains(r))
    {
        return Err("preset must be paused, unbound and match declared agents and state".into());
    }
    plan.validate()?;
    if !m.inputs.is_empty() {
        let mut settings = app.settings.clone();
        let mut pages = app.pages.clone();
        nuo_protocol::plugin::inputs::configure(
            &m.inputs,
            &mut settings,
            &mut pages,
            Default::default(),
        )?;
        if settings != app.settings || pages != app.pages {
            return Err("input defaults must preserve preset settings and pages".into());
        }
    }
    Ok(plan)
}

impl Assets {
    pub(super) fn preset_defaults(
        &self,
        m: &BundleManifest,
    ) -> Result<Option<super::PresetDefaults>, String> {
        if !m.preset {
            return Ok(None);
        }
        let plan = preset(self.0.get("example.toml").ok_or("missing preset")?, m)?;
        let app = plan.app.ok_or("missing workflow")?;
        Ok(Some(super::PresetDefaults {
            max_tasks: app.max_tasks,
            settings: app.settings,
            pages: app.pages,
        }))
    }

    pub(super) fn input_defaults(
        &self,
        m: &BundleManifest,
    ) -> Result<nuo_protocol::plugin::inputs::Values, String> {
        if m.inputs.is_empty() {
            return Ok(Default::default());
        }
        let plan = preset(self.0.get("example.toml").ok_or("missing preset")?, m)?;
        nuo_protocol::plugin::inputs::defaults(
            &m.inputs,
            &plan.app.ok_or("missing workflow")?.settings,
        )
    }

    pub(super) fn load(root: &Path, m: &BundleManifest) -> Result<Self, String> {
        let mut assets = BTreeMap::new();
        if m.metadata.icon.is_some() {
            assets.insert("icon.png".into(), crate::metadata::icon(root)?);
        }
        if m.preset {
            let bytes = read(&root.join("example.toml"), 65536)?;
            preset(&bytes, m)?;
            assets.insert("example.toml".into(), bytes);
        }
        if m.agent_templates.is_empty() {
            return Ok(Self(assets));
        }
        let (folder, file) = if root.join("agents").try_exists().map_err(message)? {
            if root.join("roles").try_exists().map_err(message)? {
                return Err("ambiguous template directories".into());
            }
            ("agents", "agent.toml")
        } else {
            ("roles", "role.toml")
        };
        for id in &m.agent_templates {
            let roles = root.join(folder);
            let role = roles.join(id);
            for p in [&roles, &role] {
                if !p.symlink_metadata().map_err(message)?.is_dir() {
                    return Err("invalid template directory".into());
                }
            }
            if crate::roles::manifest_name(&role)? != file {
                return Err("unexpected agent manifest name".into());
            }
            let bytes = read(&role.join(file), 65536)?;
            let mut spec: nuo_protocol::AgentDefinitionManifest =
                toml::from_str(std::str::from_utf8(&bytes).map_err(message)?).map_err(message)?;
            spec.validate(id)?;
            if spec.prompt_file.is_some() || !spec.permissions.confined {
                return Err("bundled agents require inline instructions and confinement".into());
            }
            if spec.metadata.icon.is_some() {
                assets.insert(
                    format!("{folder}/{id}/icon.png"),
                    crate::metadata::icon(&role)?,
                );
            }
            assets.insert(format!("{folder}/{id}/{file}"), bytes);
        }
        Ok(Self(assets))
    }

    pub(super) fn contract(
        &self,
        m: &BundleManifest,
    ) -> Result<nuo_protocol::extension_contract::ExtensionContract, String> {
        let mut contract = nuo_protocol::extension_contract::ExtensionContract::default();
        contract.provides.workflows.push(m.id.clone());
        contract.provides.agents.clone_from(&m.agent_templates);
        contract.dependencies.agents = m
            .orchestration
            .agents
            .iter()
            .filter(|id| !m.agent_templates.contains(id))
            .map(|id| m.agent_bindings.get(id).unwrap_or(id))
            .cloned()
            .collect();
        let mut tools = BTreeSet::new();
        for (path, bytes) in &self.0 {
            if path.ends_with("/agent.toml") || path.ends_with("/role.toml") {
                let spec: nuo_protocol::AgentDefinitionManifest =
                    toml::from_str(std::str::from_utf8(bytes).map_err(message)?)
                        .map_err(message)?;
                if !spec.bindings.is_empty() {
                    contract
                        .bindings
                        .insert(format!("agents/{}", spec.id), spec.bindings);
                }
                if !spec.delegation.tools.is_empty() {
                    contract
                        .delegation
                        .insert(format!("agents/{}", spec.id), spec.delegation);
                }
                tools.extend(spec.dependencies.tools);
                contract.permissions.insert(
                    format!("agents/{}", spec.id),
                    serde_json::json!(spec.permissions),
                );
            }
        }
        contract.dependencies.tools = tools.into_iter().collect();
        Ok(contract)
    }

    pub(super) fn validate_templates(&self) -> Result<(), String> {
        for (path, bytes) in &self.0 {
            if path.ends_with("/agent.toml") || path.ends_with("/role.toml") {
                crate::metadata::parse(bytes).map_err(|e| format!("{path}: {e}"))?;
            }
        }
        Ok(())
    }

    pub(super) fn hash(&self, h: &mut Sha256) {
        for (key, data) in &self.0 {
            h.update((key.len() as u64).to_be_bytes());
            h.update(key.as_bytes());
            h.update((data.len() as u64).to_be_bytes());
            h.update(data);
        }
    }
}

impl Files {
    fn entries(&self) -> impl Iterator<Item = (&str, &[u8])> {
        [
            (
                if self.bundle {
                    "plugin.toml"
                } else {
                    "app.toml"
                },
                self.spec.as_slice(),
            ),
            ("app.wasm", self.module.as_slice()),
        ]
        .into_iter()
        .filter(|(_, bytes)| !bytes.is_empty())
        .chain(
            self.assets
                .0
                .iter()
                .map(|(key, data)| (key.as_str(), data.as_slice())),
        )
    }

    pub(super) fn publish(&self, dir: &Path, dest: &Path) -> Result<(), String> {
        fs::create_dir_all(dir).map_err(message)?;
        let stage = tempfile::tempdir_in(dir).map_err(message)?;
        for (rel, data) in self.entries() {
            let path = stage.path().join(rel);
            fs::create_dir_all(path.parent().ok_or("invalid asset")?).map_err(message)?;
            fs::write(path, data).map_err(message)?;
        }
        if dest.try_exists().map_err(message)? {
            return Err("destination exists".into());
        }
        fs::rename(stage.path(), dest).map_err(message)
    }

    pub(super) fn exact_tree(&self, dir: &Path) -> Result<(), String> {
        let mut expected = BTreeSet::new();
        for (rel, _) in self.entries() {
            let mut p = Path::new(rel);
            while !p.as_os_str().is_empty() {
                expected.insert(dir.join(p));
                p = p.parent().ok_or("invalid template path")?;
            }
        }
        let mut dirs = vec![dir.to_owned()];
        while let Some(parent) = dirs.pop() {
            for entry in fs::read_dir(parent).map_err(message)? {
                let entry = entry.map_err(message)?;
                if !expected.remove(&entry.path()) {
                    return Err("unexpected file in revision".into());
                }
                if entry.file_type().map_err(message)?.is_dir() {
                    dirs.push(entry.path())
                }
            }
        }
        if !expected.is_empty() {
            return Err("missing package assets".into());
        }
        Ok(())
    }
}

pub(crate) fn stage_workflow(
    dir: &Path,
    out: Option<&Path>,
    member_id: Option<&str>,
) -> Result<(nuo_protocol::extension::ExtensionMetadata, Revision), String> {
    let files = Files::load(dir)?;
    let metadata = files.source_metadata()?;
    let manifest = files.declaration()?;
    if manifest.origin.is_some() || !manifest.agent_bindings.is_empty() {
        return Err("workflow bindings are assigned during member activation".into());
    }
    if let Some(id) = member_id
        && (manifest.id != id || !manifest.agent_templates.is_empty())
    {
        return Err(
            "workflow member must match its ID and declare agents at the extension root".into(),
        );
    }
    let module = files.compile()?;
    let contract = files.assets.contract(&manifest)?;
    if let Some(out) = out {
        files.publish(out, &out.join(&manifest.id))?;
    }
    Ok((
        metadata,
        Revision {
            input_defaults: Default::default(),
            manifest,
            digest: module.digest,
            contract,
        },
    ))
}

pub fn pack(dir: &Path, out: Option<&Path>) -> Result<String, String> {
    let (metadata, revision) = stage_workflow(dir, out, None)?;
    let mut report = serde_json::json!(revision.contract);
    report["kind"] = "bundle".into();
    report["id"] = revision.manifest.id.into();
    report["digest"] = revision.digest.into();
    report["metadata"] = serde_json::json!(metadata);
    Ok(report.to_string())
}

/// Emit only a paused plan. Never merge grants from example configuration.
pub fn draft(digest: &str, id: &str, session: &str) -> Result<String, String> {
    let files = Files::load(&installed(digest)?)?;
    if files.digest() != digest {
        return Err("installed revision changed".into());
    }
    let m = files.declaration()?;
    let mut plan = preset(files.assets.0.get("example.toml").ok_or("no preset")?, &m)?;
    plan.id = id.into();
    plan.session = session.into();
    let app = plan.app.as_mut().ok_or("missing orchestration")?;
    app.sha256 = digest.into();
    for role in std::iter::once(&mut plan.role).chain(&mut app.delegates) {
        if let Some(id) = m.agent_bindings.get(role) {
            role.clone_from(id);
        }
    }
    plan.validate()?;
    toml::to_string(&Preset {
        schedules: vec![plan],
    })
    .map_err(message)
}

#[cfg(test)]
mod tests {
    use super::{BundleManifest, preset};

    #[test]
    fn presets_cannot_grant_model_routes() {
        let manifest: BundleManifest = toml::from_str(
            r#"schema_version=1
id="example"
name="Example"
version="1"
preset=true
[orchestration]
agents=["explore"]
state_version=1
abi=2
[[actions]]
id="run"
title="Run"
operation="trigger"
"#,
        )
        .unwrap();
        let mut example = format!(
            r#"[[schedules]]
id="example"
enabled=false
session="REPLACE_SESSION"
agent="explore"
prompt="check"
every_secs=600
max_runs=1
[schedules.app]
id="example"
sha256="{}"
state_version=1
max_tasks=1
max_cost_nano_usd=1000000
"#,
            "0".repeat(64)
        );
        assert!(preset(example.as_bytes(), &manifest).is_ok());
        example.push_str(
            r#"[schedules.app.routing]
private=false
max_nano_per_m=10000000
[[schedules.app.routing.routes]]
roles=["explore"]
connection="main"
provider="lab"
model="mock"
endpoint="https://lab.example/v1"
"#,
        );
        assert_eq!(
            preset(example.as_bytes(), &manifest).unwrap_err(),
            "only the owner can configure workflow model routes"
        );
    }
}
