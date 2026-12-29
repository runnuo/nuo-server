//! Content-addressed, import-free decision modules. Installation only makes
//! bytes available. Each schedule must separately authorize the exact digest.
mod assets;
mod strategy;
pub(crate) use assets::stage_workflow;
pub use assets::{draft, pack};
use nuo_app_sdk::{ABI, ABI_V3, ABI_V4, Action, Event, MAX_INPUT, MAX_OUTPUT};
use nuo_protocol::plugin::bundle::{BundleManifest, Revision, Strategy};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
};
use wasmi::{Config, Engine, Instance, Linker, Module, Store, StoreLimits, StoreLimitsBuilder};

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub abi: u32,
    pub id: String,
    pub version: String,
    pub state_version: u32,
    pub roles: Vec<String>,
    #[serde(default)]
    pub change_keys: bool,
    #[serde(default)]
    pub receipt_diagnostics: bool,
}

pub struct Package {
    bindings: std::collections::BTreeMap<String, String>,
    pub manifest: Manifest,
    pub digest: String,
    driver: Driver,
}

enum Driver {
    Wasm(Box<Wasm>),
    Builtin(strategy::Builtin),
}

struct Wasm {
    engine: Engine,
    module: Module,
}

fn message(e: impl std::fmt::Display) -> String {
    e.to_string()
}
fn root() -> PathBuf {
    nuo_persistence::config::Config::server_config_file_path().with_file_name("apps")
}
fn installed(digest: &str) -> Result<PathBuf, String> {
    if digest.len() != 64
        || !digest
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    {
        return Err("invalid app digest".into());
    }
    Ok(root().join(digest))
}
fn read(path: &Path, limit: u64) -> Result<Vec<u8>, String> {
    if !path.symlink_metadata().map_err(message)?.is_file() {
        return Err("expected a regular application file".into());
    }
    let mut data = Vec::new();
    fs::File::open(path)
        .map_err(message)?
        .take(limit + 1)
        .read_to_end(&mut data)
        .map_err(message)?;
    if data.is_empty() || data.len() as u64 > limit {
        return Err("invalid application file size".into());
    }
    Ok(data)
}

struct Files {
    assets: assets::Assets,
    bundle: bool,
    spec: Vec<u8>,
    module: Vec<u8>,
}
impl Files {
    fn load(dir: &Path) -> Result<Self, String> {
        if !dir.symlink_metadata().map_err(message)?.is_dir() {
            return Err("expected an app directory".into());
        }
        let bundle = dir.join("plugin.toml").try_exists().map_err(message)?;
        if bundle && dir.join("app.toml").try_exists().map_err(message)? {
            return Err("ambiguous plugin manifests".into());
        }
        let mut files = Self {
            assets: Default::default(),
            bundle,
            spec: read(
                &dir.join(if bundle { "plugin.toml" } else { "app.toml" }),
                8192,
            )?,
            module: Vec::new(),
        };
        if bundle {
            let declaration = files.declaration()?;
            files.assets = assets::Assets::load(dir, &declaration)?;
            if !declaration.orchestration.strategy.is_wasm() {
                if dir.join("app.wasm").try_exists().map_err(message)? {
                    return Err("native strategy cannot include app.wasm".into());
                }
                return Ok(files);
            }
        }
        files.module = read(&dir.join("app.wasm"), 4 * 1024 * 1024)?;
        Ok(files)
    }
    fn digest(&self) -> String {
        let mut hash = Sha256::new();
        if self.bundle {
            hash.update(b"nuo.plugin/1\0")
        } else {
            hash.update(b"nuo.app/1\0")
        }
        hash.update((self.spec.len() as u64).to_be_bytes());
        hash.update(&self.spec);
        if self.bundle {
            hash.update((self.module.len() as u64).to_be_bytes());
            self.assets.hash(&mut hash);
        }
        hash.update(&self.module);
        hex::encode(hash.finalize())
    }
    // Old revisions remain readable under their existing digest.
    fn source_metadata(&self) -> Result<nuo_protocol::extension::ExtensionMetadata, String> {
        self.assets.validate_templates()?;
        crate::metadata::parse(&self.spec)
    }
    fn declaration(&self) -> Result<BundleManifest, String> {
        if !self.bundle {
            return Err("legacy decision module has no extension declarations".into());
        }
        let manifest: BundleManifest =
            toml::from_str(std::str::from_utf8(&self.spec).map_err(message)?).map_err(message)?;
        manifest.validate()?;
        Ok(manifest)
    }
    fn compile(&self) -> Result<Package, String> {
        let mut strategy = Strategy::Wasm;
        let mut bindings = std::collections::BTreeMap::new();
        let manifest: Manifest = if self.bundle {
            let b = self.declaration()?;
            let o = b.orchestration;
            strategy = o.strategy;
            bindings = b.agent_bindings;
            Manifest {
                id: b.id,
                version: b.version,
                abi: o.abi,
                state_version: o.state_version,
                roles: o
                    .agents
                    .into_iter()
                    .map(|id| bindings.get(&id).cloned().unwrap_or(id))
                    .collect(),
                change_keys: o.change_keys,
                receipt_diagnostics: o.receipt_diagnostics,
            }
        } else {
            toml::from_str(std::str::from_utf8(&self.spec).map_err(message)?).map_err(message)?
        };
        if !matches!(manifest.abi, 1 | ABI | ABI_V3 | ABI_V4)
            || ((manifest.change_keys || manifest.receipt_diagnostics) && manifest.abi < ABI)
            || manifest.state_version == 0
            || !nuo_persistence::config::Schedule::valid_topic(&manifest.id)
            || manifest.version.is_empty()
            || manifest.version.len() > 64
            || !manifest
                .version
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".-+".contains(&b))
            || !(1..=8).contains(&manifest.roles.len())
            || manifest.roles.iter().enumerate().any(|(i, r)| {
                !nuo_protocol::is_valid_agent_definition_id(r) || manifest.roles[..i].contains(r)
            })
        {
            return Err("invalid application contract".into());
        }
        let driver = match strategy {
            Strategy::Pipeline => Driver::Builtin(strategy::Builtin::Pipeline),
            Strategy::Parallel => Driver::Builtin(strategy::Builtin::Parallel),
            Strategy::Wasm => Driver::Wasm(Box::new(Wasm::compile(&self.module)?)),
        };
        Ok(Package {
            bindings,
            manifest,
            digest: self.digest(),
            driver,
        })
    }
}

impl Package {
    pub(crate) fn from_directory(dir: &Path) -> Result<Self, String> {
        Files::load(dir)?.compile()
    }
    pub fn open(digest: &str) -> Result<Self, String> {
        let files = Files::load(&installed(digest)?)?;
        if files.digest() != digest {
            return Err("installed app changed".into());
        }
        files.compile()
    }

    pub fn decide(&self, event: &Event) -> Result<Action, String> {
        // Validate inline values before cloning, serializing or remapping
        // runtime agent IDs to the logical names expected by the guest.
        if event.abi != self.manifest.abi
            || (event.change.is_some() && !self.manifest.change_keys)
            || event.results.iter().any(|r| {
                !r.valid_for_abi(event.abi)
                    || (r.ok == Some(true)
                        && r.tool.as_deref().is_some_and(|name| {
                            !self.manifest.roles.contains(&r.role)
                                || !nuo_protocol::spawn::is_workflow_tool_name(name)
                        }))
                    || (!self.manifest.receipt_diagnostics
                        && (r.read_status.is_some() || r.observed_at.is_some()))
            })
        {
            return Err("invalid app event".into());
        }
        let mut guest = std::borrow::Cow::Borrowed(event);
        if !self.bindings.is_empty() && matches!(self.driver, Driver::Wasm(_)) {
            for receipt in &mut guest.to_mut().results {
                if let Some((name, _)) = self.bindings.iter().find(|(_, id)| **id == receipt.role) {
                    receipt.role.clone_from(name);
                }
            }
        }
        let bytes = serde_json::to_vec(&guest).map_err(message)?;
        if bytes.len() > MAX_INPUT {
            return Err("invalid app event".into());
        }
        match &self.driver {
            Driver::Builtin(strategy) => strategy.decide(event, &self.manifest.roles),
            Driver::Wasm(wasm) => {
                let mut action = wasm.decide(&bytes, self.manifest.abi)?;
                let bind = |role: &mut String| -> Result<(), String> {
                    if let Some(id) = self.bindings.get(role) {
                        role.clone_from(id)
                    } else if self.bindings.values().any(|id| id == role) {
                        return Err("expected a logical agent name".into());
                    }
                    Ok(())
                };
                match &mut action {
                    Action::Run { role, .. }
                    | Action::Read { role, .. }
                    | Action::Tool { role, .. } => bind(role)?,
                    Action::Batch { runs, .. } => {
                        for run in runs {
                            bind(&mut run.role)?
                        }
                    }
                    _ => {}
                }
                Ok(action)
            }
        }
    }
}

impl Wasm {
    fn compile(bytes: &[u8]) -> Result<Self, String> {
        let mut config = Config::default();
        config.consume_fuel(true);
        let engine = Engine::new(&config);
        let module = Module::new(&engine, bytes).map_err(message)?;
        if module.imports().next().is_some() {
            return Err("application imports are forbidden".into());
        }
        let wasm = Self { engine, module };
        wasm.instantiate()?;
        Ok(wasm)
    }
    fn instantiate(&self) -> Result<(Store<StoreLimits>, Instance), String> {
        let limits = StoreLimitsBuilder::new()
            .memory_size(16 * 1024 * 1024)
            .memories(1)
            .instances(1)
            .tables(1)
            .table_elements(16384)
            .trap_on_grow_failure(true)
            .build();
        let mut store = Store::new(&self.engine, limits);
        store.limiter(|state| state);
        store.set_fuel(30_000_000).map_err(message)?;
        let instance = Linker::new(&self.engine)
            .instantiate_and_start(&mut store, &self.module)
            .map_err(message)?;
        instance
            .get_memory(&store, "memory")
            .ok_or("app must export memory")?;
        instance
            .get_typed_func::<i32, i32>(&store, "nuo_input")
            .map_err(message)?;
        instance
            .get_typed_func::<(), i64>(&store, "nuo_decide")
            .map_err(message)?;
        Ok((store, instance))
    }

    fn decide(&self, bytes: &[u8], abi: u32) -> Result<Action, String> {
        let (mut store, instance) = self.instantiate()?;
        let memory = instance
            .get_memory(&store, "memory")
            .ok_or("missing guest memory")?;
        let offset = instance
            .get_typed_func::<i32, i32>(&store, "nuo_input")
            .map_err(message)?
            .call(&mut store, bytes.len() as i32)
            .map_err(message)?;
        if offset <= 0 {
            return Err("app rejected input".into());
        }
        memory
            .write(&mut store, offset as usize, bytes)
            .map_err(message)?;
        let result = instance
            .get_typed_func::<(), i64>(&store, "nuo_decide")
            .map_err(message)?
            .call(&mut store, ())
            .map_err(message)? as u64;
        let len = result as u32 as usize;
        if !(1..=MAX_OUTPUT).contains(&len) {
            return Err("invalid app output size".into());
        }
        let mut output = vec![0; len];
        memory
            .read(&store, (result >> 32) as usize, &mut output)
            .map_err(message)?;
        let action: Action = serde_json::from_slice(&output).map_err(|_| "invalid app action")?;
        if abi == 1
            && (matches!(action, Action::Batch { .. })
                || matches!(&action, Action::Commit { findings, structured_report, .. } if !findings.is_empty() || structured_report.is_some()))
        {
            return Err("action requires application ABI 2".into());
        }
        if abi < ABI_V3 && matches!(action, Action::Tool { .. } | Action::AwaitHuman { .. }) {
            return Err("action requires application ABI 3".into());
        }
        if abi != ABI_V4 && matches!(action, Action::AwaitForm { .. }) {
            return Err("forms require application ABI 4".into());
        }
        Ok(action)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PresetDefaults {
    pub max_tasks: u32,
    pub settings: serde_json::Value,
    pub pages: Vec<String>,
}

pub fn preset_defaults(digest: &str) -> Result<Option<PresetDefaults>, String> {
    let files = Files::load(&installed(digest)?)?;
    if files.digest() != digest {
        return Err("installed plugin revision changed".into());
    }
    if !files.bundle {
        return Ok(None);
    }
    let manifest = files.declaration()?;
    files.assets.preset_defaults(&manifest)
}

pub fn revision(digest: &str) -> Result<Revision, String> {
    load_revision(digest, false)
}

fn load_revision(digest: &str, owner_inventory: bool) -> Result<Revision, String> {
    let files = Files::load(&installed(digest)?)?;
    if files.digest() != digest {
        return Err("installed plugin revision changed".into());
    }
    let manifest = files.declaration()?;
    Ok(Revision {
        input_defaults: if owner_inventory {
            files.assets.input_defaults(&manifest)?
        } else {
            Default::default()
        },
        contract: files.assets.contract(&manifest)?,
        manifest,
        digest: digest.to_owned(),
    })
}

pub fn inventory() -> Result<Vec<Revision>, String> {
    let mut out = Vec::new();
    if !root().try_exists().map_err(message)? {
        return Ok(out);
    }
    for entry in fs::read_dir(root()).map_err(message)? {
        let entry = entry.map_err(message)?;
        if !entry.file_type().map_err(message)?.is_dir()
            || !entry.path().join("plugin.toml").is_file()
        {
            continue;
        }
        let Some(digest) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        match load_revision(&digest, true) {
            Ok(item) => out.push(item),
            Err(e) => tracing::warn!(%digest,%e,"skipping invalid plugin revision"),
        }
    }
    out.sort_by(|a, b| (&a.manifest.id, &a.digest).cmp(&(&b.manifest.id, &b.digest)));
    Ok(out)
}

pub fn command(op: &str, argument: &str) -> Result<serde_json::Value, String> {
    command_with_origin(op, argument, None)
}
pub(crate) fn command_with_origin(
    op: &str,
    argument: &str,
    origin: Option<&nuo_protocol::extension_contract::MemberOrigin>,
) -> Result<serde_json::Value, String> {
    if op == "uninstall" {
        let dir = installed(argument)?;
        let files = Files::load(&dir)?;
        if files.digest() != argument {
            return Err("refusing to remove modified revision".into());
        }
        files.exact_tree(&dir)?;
        let temp = tempfile::tempdir_in(root()).map_err(message)?;
        fs::rename(&dir, temp.path().join("retired")).map_err(message)?;
        temp.close().map_err(message)?;
        return Ok(serde_json::json!({"removed":argument}));
    }
    if !matches!(op, "check" | "install" | "decide") {
        return Err("expected check DIR, decide DIR, install DIR or uninstall DIGEST".into());
    }
    let files = Files::load(Path::new(argument))?;
    if files.bundle {
        files.source_metadata()?;
        if op == "install" {
            let spec = files.declaration()?;
            if spec.origin.as_ref() != origin
                || (origin.is_none() && !spec.agent_bindings.is_empty())
            {
                return Err("workflow bindings are assigned during member activation".into());
            }
        }
    }
    let pkg = files.compile()?;
    if op == "decide" {
        let mut input = Vec::new();
        std::io::stdin()
            .lock()
            .take(MAX_INPUT as u64 + 1)
            .read_to_end(&mut input)
            .map_err(message)?;
        if input.len() > MAX_INPUT {
            return Err("oversized app input".into());
        }
        let event = serde_json::from_slice(&input).map_err(|_| "invalid app event")?;
        return serde_json::to_value(pkg.decide(&event)?).map_err(message);
    }
    if op == "install" {
        let dest = installed(&pkg.digest)?;
        fs::create_dir_all(root()).map_err(message)?;
        if !dest.try_exists().map_err(message)? {
            files.publish(&root(), &dest)?;
        }
        Package::open(&pkg.digest)?;
    }
    Ok(serde_json::json!({"manifest":pkg.manifest,"sha256":pkg.digest,"installed":op=="install"}))
}

/// An owner can revoke a staged revision while a child is in the admission queue.
pub async fn present(digest: &str) -> bool {
    let Ok(dir) = installed(digest) else {
        return false;
    };
    let expected = digest.to_owned();
    tokio::task::spawn_blocking(move || {
        Files::load(&dir).is_ok_and(|files| files.digest() == expected)
    })
    .await
    .unwrap_or(false)
}

#[cfg(test)]
mod tests;
