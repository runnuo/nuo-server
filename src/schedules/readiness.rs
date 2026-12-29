//! Owner observations only. Never attach a thread, execute a plugin, change
//! a grant, or use a diagnostic result to authorize a request.
use super::{ControlHost, LiveSession, required_roles, role_granted};
use nuo_persistence::{
    config::{AppPlan, Config, Schedule},
    db::PersistenceHandle,
};
use nuo_plugin_host::lifecycle::{self, Package};
use nuo_protocol::{
    AgentDefinition, PluginAdmission, PluginKind as Kind, SpawnCatalog, SpawnTemplate,
    plugin::{
        bundle::BundleManifest,
        readiness::{DependencyIssue as Issue, ParentCheck, WorkflowReadiness},
        runtime::WorkflowUsage,
    },
};
use std::{collections::HashMap, path::Path};

pub(super) struct Checks {
    db: PersistenceHandle,
    sessions: HashMap<String, Result<LiveSession, ParentCheck>>,
    tools: HashMap<String, Option<(Package, PluginAdmission)>>,
    model: Config,
    route: std::sync::OnceLock<nuo_protocol::plugin::readiness::DefaultRoute>,
}

impl Checks {
    pub async fn capture(host: &dyn ControlHost, cfg: &Config) -> Result<Self, String> {
        let mut sessions = HashMap::new();
        for p in cfg.schedules.iter().filter(|p| p.app.is_some()) {
            if sessions.contains_key(&p.session) {
                continue;
            }
            let Some(live) = host.live_session(&p.session).await else {
                continue;
            };
            sessions.insert(p.session.clone(), live);
        }
        let model = host.schedule_config().read().await.clone();
        Ok(Self {
            db: host.database()?,
            sessions,
            tools: HashMap::new(),
            model,
            route: Default::default(),
        })
    }

    pub fn inspect(
        &mut self,
        cfg: &Config,
        plan: &Schedule,
        spec: &AppPlan,
        manifest: &BundleManifest,
        usage: &WorkflowUsage,
    ) -> WorkflowReadiness {
        let live = self.sessions.get(&plan.session);
        let row = self.db.with_reader(|r| r.get_session(&plan.session));
        let parent = match &row {
            Err(_) => ParentCheck::Unavailable,
            Ok(None) => ParentCheck::Missing,
            Ok(Some(r)) if r.origin != "trunk" => ParentCheck::NotUserThread,
            Ok(Some(_)) => match live {
                Some(Ok(h)) if h.runtime.permits_scheduled_spawn() => ParentCheck::Hosted,
                Some(Ok(_)) => ParentCheck::NoSpawn,
                Some(Err(status)) => *status,
                None => ParentCheck::Saved,
            },
        };
        let workspace = row
            .ok()
            .flatten()
            .and_then(|r| r.workspace_root)
            .is_some_and(|path| Path::new(&path).is_dir());
        let mut check = WorkflowReadiness {
            parent,
            default_route: *self
                .route
                .get_or_init(|| nuo_model_routing::routing::default_route_check(&self.model)),
            issues: Vec::new(),
            truncated: false,
        };
        let mut add = |issue| add_issue(&mut check, issue);
        plan_checks(cfg, plan, spec, manifest, usage, &mut add);
        let builtin = SpawnCatalog::builtins();
        let hosted = live.and_then(|r| r.as_ref().ok());
        let mut deps = Dependencies {
            db: &self.db,
            tools: &mut self.tools,
            workspace,
            hosted,
            builtin,
            grants: &cfg.collaboration.delegated_tools,
            active: &self.model.collaboration.delegated_tools,
        };
        for name in &manifest.orchestration.agents {
            deps.agent(name, manifest, &mut add);
        }
        check
    }
}

fn add_issue(check: &mut WorkflowReadiness, issue: Issue) {
    if check.issues.contains(&issue) {
        return;
    }
    if check.issues.len() < 16 {
        check.issues.push(issue)
    } else {
        check.truncated = true
    }
}

fn plan_checks(
    cfg: &Config,
    plan: &Schedule,
    spec: &AppPlan,
    manifest: &BundleManifest,
    usage: &WorkflowUsage,
    add: &mut impl FnMut(Issue),
) {
    let orchestration = &manifest.orchestration;
    if plan.on_change.is_some() && !orchestration.change_keys {
        add(Issue::ChangeTrigger)
    }
    if !orchestration.strategy.is_wasm() && orchestration.agents.len() > spec.max_tasks as usize {
        add(Issue::TaskBudget)
    }
    for action in &spec.remote_actions {
        if !manifest.actions.iter().any(|a| a.id == *action) {
            add(Issue::SharedAction {
                action: action.clone(),
            })
        }
    }
    if usage.incomplete
        && (spec.task_budget_nano_usd.is_some()
            || spec.cycle_budget_nano_usd.is_some()
            || spec.max_cost_nano_usd.is_some())
    {
        add(Issue::IncompleteSpend)
    } else if spec
        .max_cost_nano_usd
        .is_some_and(|limit| usage.cost_nano_usd >= limit)
    {
        add(Issue::SpendLimit)
    }

    for id in required_roles(plan) {
        if !role_granted(cfg.collaboration.spawn.as_deref(), id) {
            add(Issue::SpawnGrant { agent: id.into() })
        }
    }
    for name in &orchestration.agents {
        let id = manifest.agent_bindings.get(name).unwrap_or(name);
        let agent = id.clone();
        if !required_roles(plan).any(|r| r == id) {
            add(Issue::PlanAgent {
                agent: agent.clone(),
            })
        }
    }
}

struct Dependencies<'a> {
    db: &'a PersistenceHandle,
    tools: &'a mut HashMap<String, Option<(Package, PluginAdmission)>>,
    workspace: bool,
    hosted: Option<&'a LiveSession>,
    builtin: SpawnCatalog,
    grants: &'a [nuo_protocol::spawn::DelegatedToolGrant],
    active: &'a [nuo_protocol::spawn::DelegatedToolGrant],
}
impl Dependencies<'_> {
    fn agent(&mut self, name: &str, manifest: &BundleManifest, add: &mut impl FnMut(Issue)) {
        let id = manifest
            .agent_bindings
            .get(name)
            .map_or(name, String::as_str);
        let agent = id.to_owned();
        let hosted = self.hosted;
        if let Some(template) = self.builtin.get(id) {
            if !template.supports_schedule() {
                add(Issue::AgentPolicy {
                    agent: agent.clone(),
                });
            }
            if hosted.is_some_and(|h| h.runtime.catalog().get(id).is_none()) {
                add(Issue::SessionAgent { agent })
            }
            return;
        }
        let Ok(pkg) = lifecycle::inspect(&lifecycle::root(Kind::Agent).join(id), Kind::Agent, id)
        else {
            add(Issue::AgentMissing { agent });
            return;
        };
        if let Some(owner) = &manifest.origin
            && manifest.agent_bindings.contains_key(name)
        {
            let mut expected = owner.clone();
            expected.member = name.to_owned();
            if pkg.origin().ok().flatten() != Some(expected) {
                add(Issue::AgentOrigin {
                    agent: agent.clone(),
                })
            }
        }
        let admission = pkg.admission(self.db).unwrap_or(PluginAdmission::Invalid);
        if !matches!(
            admission,
            PluginAdmission::NotRequired | PluginAdmission::Trusted
        ) {
            add(Issue::AgentAdmission {
                agent: agent.clone(),
                admission,
            })
        }
        let Ok(def) = nuo_plugin_host::roles::load_plugin_package(&pkg.dir, id) else {
            add(Issue::AgentMissing { agent });
            return;
        };
        let template = SpawnTemplate::from_definition(AgentDefinition::from_plugin(&def));
        if !template.supports_schedule() {
            add(Issue::AgentPolicy {
                agent: agent.clone(),
            });
        }
        if def.manifest.workspace_bound() && !self.workspace {
            add(Issue::Workspace {
                agent: agent.clone(),
            })
        }
        let available = hosted.and_then(|h| {
            if h.digests.get(id) != Some(&pkg.digest) {
                return None;
            }
            h.runtime.available_child_tools(id)
        });
        if hosted.is_some() && available.is_none() {
            add(Issue::SessionAgent {
                agent: agent.clone(),
            })
        }
        self.tool_dependencies(&def.manifest, available.as_deref(), add);
    }

    fn tool_dependencies(
        &mut self,
        def: &nuo_protocol::agent_manifest::AgentDefinitionManifest,
        available: Option<&[String]>,
        add: &mut impl FnMut(Issue),
    ) {
        let agent = &def.id;
        let profile = self.hosted.and_then(|h| h.runtime.catalog().get(agent));
        for package in &def.dependencies.tools {
            let loaded = self.tools.entry(package.clone()).or_insert_with(|| {
                let tool = lifecycle::inspect(
                    &lifecycle::root(Kind::Tool).join(package),
                    Kind::Tool,
                    package,
                )
                .ok()?;
                let admission = tool.admission(self.db).unwrap_or(PluginAdmission::Invalid);
                Some((tool, admission))
            });
            let Some((tool_pkg, admission)) = loaded else {
                add(Issue::ToolMissing {
                    package: package.clone(),
                });
                continue;
            };
            if *admission != PluginAdmission::Trusted {
                add(Issue::ToolAdmission {
                    package: package.clone(),
                    admission: *admission,
                })
            }
            for (tool, binding) in &def.bindings.tools {
                if &binding.package != package {
                    continue;
                }
                if tool_pkg
                    .check_binding(tool, binding, Some(&def.delegation))
                    .is_err()
                {
                    add(Issue::ToolBinding {
                        agent: agent.clone(),
                        package: package.clone(),
                        tool: tool.clone(),
                    });
                } else if let Some(issue) = Issue::delegated_tool(
                    def,
                    package,
                    tool,
                    self.grants,
                    self.active,
                    profile.as_deref(),
                    available,
                ) {
                    add(issue);
                }
            }
        }
    }
}
