//! Read-only dependency, binding, collision, and orphan member diagnostics
//! for installed plugin packages (`nuo-server plugin doctor [--json]`).

use super::*;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Error,
    Warning,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DoctorIssue {
    pub severity: Severity,
    pub code: String,
    pub subject: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct DoctorSummary {
    pub tools: usize,
    pub agents: usize,
    pub providers: usize,
    pub workflows: usize,
    pub extensions: usize,
    pub errors: usize,
    pub warnings: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DoctorReport {
    pub ok: bool,
    pub summary: DoctorSummary,
    pub issues: Vec<DoctorIssue>,
}

impl DoctorReport {
    pub fn render_human(&self) -> String {
        let status = if self.ok { "OK" } else { "FAILED" };
        let mut lines = vec![format!(
            "Plugin doctor: {status} ({} tool(s), {} agent(s), {} provider(s), {} workflow(s), {} extension(s); {} error(s), {} warning(s))",
            self.summary.tools,
            self.summary.agents,
            self.summary.providers,
            self.summary.workflows,
            self.summary.extensions,
            self.summary.errors,
            self.summary.warnings
        )];
        for issue in &self.issues {
            let tag = match issue.severity {
                Severity::Error => "ERROR",
                Severity::Warning => "WARN ",
            };
            lines.push(format!(
                "  [{tag}] {} ({}): {}",
                issue.subject, issue.code, issue.message
            ));
            if let Some(hint) = &issue.hint {
                lines.push(format!("          hint: {hint}"));
            }
        }
        lines.join("\n")
    }
}

/// Inspect all installed tool, agent, provider, workflow, and extension
/// packages without mutating disk state or requiring a running daemon.
pub fn run() -> DoctorReport {
    let mut issues = Vec::new();
    let mut summary = DoctorSummary::default();

    let mut installed_tools: BTreeMap<String, Package> = BTreeMap::new();
    let mut installed_agents: BTreeMap<String, Package> = BTreeMap::new();
    let mut installed_providers: BTreeMap<String, Package> = BTreeMap::new();
    let mut member_origins: Vec<(
        Kind,
        String,
        Option<nuo_protocol::extension_contract::MemberOrigin>,
    )> = Vec::new();

    for kind in Kind::ALL {
        let dir = root(kind);
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if !ft.is_dir() {
                continue;
            }
            let Some(id) = path.file_name().and_then(|n| n.to_str()).map(str::to_owned) else {
                continue;
            };
            if !is_valid_agent_definition_id(&id) || !has_manifest(&path, kind) {
                continue;
            }
            match inspect(&path, kind, &id) {
                Ok(pkg) => {
                    let origin = pkg.origin().ok().flatten();
                    member_origins.push((kind, id.clone(), origin));
                    match kind {
                        Kind::Tool => {
                            installed_tools.insert(id, pkg);
                        }
                        Kind::Agent => {
                            installed_agents.insert(id, pkg);
                        }
                        Kind::Provider => {
                            installed_providers.insert(id, pkg);
                        }
                    }
                }
                Err(err_msg) => {
                    issues.push(DoctorIssue {
                        severity: Severity::Error,
                        code: "invalid_package".into(),
                        subject: format!("{}/{}", kind.as_str(), id),
                        message: err_msg,
                        hint: Some(format!(
                            "reinstall or remove with `nuo-server plugin uninstall {} {id} --force`",
                            kind.as_str()
                        )),
                    });
                }
            }
        }
    }

    summary.tools = installed_tools.len();
    summary.agents = installed_agents.len();
    summary.providers = installed_providers.len();

    // 1. Build exported tool-name -> provider-packages index to detect collisions.
    let mut tool_providers: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (pkg_id, pkg) in &installed_tools {
        if let Ok(names) = tool_names(&pkg.manifest) {
            for name in names.iter().filter_map(Value::as_str) {
                tool_providers
                    .entry(name.to_owned())
                    .or_default()
                    .push(pkg_id.clone());
            }
        }
    }
    let colliding_tools: BTreeMap<String, Vec<String>> = tool_providers
        .iter()
        .filter(|(_, pkgs)| pkgs.len() > 1)
        .map(|(name, pkgs)| (name.clone(), pkgs.clone()))
        .collect();
    for (tool_name, pkgs) in &colliding_tools {
        issues.push(DoctorIssue {
            severity: Severity::Warning,
            code: "duplicate_tool_export".into(),
            subject: format!("tool-name/{tool_name}"),
            message: format!(
                "tool name '{tool_name}' is exported by multiple packages: {}",
                pkgs.join(", ")
            ),
            hint: Some(
                "pin an explicit [bindings.tools] entry in each agent that uses this tool".into(),
            ),
        });
    }

    // Track packages actively referenced by agents or workflows for orphan detection.
    let mut referenced_tools: BTreeSet<String> = BTreeSet::new();
    let mut referenced_agents: BTreeSet<String> = BTreeSet::new();

    // 2. Audit installed Agents: dependencies.tools, [bindings.tools], and ambiguous capabilities.
    for (agent_id, pkg) in &installed_agents {
        let Ok(contract) = pkg.contract() else {
            issues.push(DoctorIssue {
                severity: Severity::Error,
                code: "invalid_agent_contract".into(),
                subject: format!("agent/{agent_id}"),
                message: "could not parse agent dependency or binding contract".into(),
                hint: None,
            });
            continue;
        };

        for dep_tool in &contract.dependencies.tools {
            referenced_tools.insert(dep_tool.clone());
            if !installed_tools.contains_key(dep_tool) {
                issues.push(DoctorIssue {
                    severity: Severity::Error,
                    code: "missing_tool_dependency".into(),
                    subject: format!("agent/{agent_id}"),
                    message: format!("requires tool package '{dep_tool}', which is not installed"),
                    hint: Some(format!(
                        "install tool package '{dep_tool}' before enabling agent '{agent_id}'"
                    )),
                });
            }
        }

        let mut bound_tool_names: BTreeSet<String> = BTreeSet::new();
        for (member, selection) in &contract.bindings {
            for (tool_name, binding) in &selection.tools {
                bound_tool_names.insert(tool_name.clone());
                referenced_tools.insert(binding.package.clone());
                match installed_tools.get(&binding.package) {
                    None => {
                        issues.push(DoctorIssue {
                            severity: Severity::Error,
                            code: "missing_bound_tool_package".into(),
                            subject: format!("agent/{agent_id}"),
                            message: format!(
                                "binds tool '{tool_name}' to missing tool package '{}'",
                                binding.package
                            ),
                            hint: Some(format!(
                                "install tool package '{}' or update [bindings.tools.{tool_name}]",
                                binding.package
                            )),
                        });
                    }
                    Some(tool_pkg) => {
                        if let Err(reason) = tool_pkg.check_binding(
                            tool_name,
                            binding,
                            contract.delegation.get(member),
                        ) {
                            issues.push(DoctorIssue {
                                severity: Severity::Error,
                                code: "broken_tool_binding".into(),
                                subject: format!("agent/{agent_id}"),
                                message: format!("binding for tool '{tool_name}' failed: {reason}"),
                                hint: Some(format!(
                                    "install a compatible version of '{}' exporting '{tool_name}'",
                                    binding.package
                                )),
                            });
                        }
                    }
                }
            }
        }

        // Check capabilities.tools against colliding exports when no explicit binding exists.
        if let Some(cap_tools) = pkg.manifest["capabilities"]["tools"].as_array() {
            for tool_name in cap_tools.iter().filter_map(Value::as_str) {
                if !bound_tool_names.contains(tool_name)
                    && let Some(pkgs) = colliding_tools.get(tool_name)
                {
                    issues.push(DoctorIssue {
                        severity: Severity::Error,
                        code: "ambiguous_tool_for_agent".into(),
                        subject: format!("agent/{agent_id}"),
                        message: format!(
                            "requests tool '{tool_name}' without [bindings.tools.{tool_name}], which is ambiguously exported by {}",
                            pkgs.join(", ")
                        ),
                        hint: Some(format!(
                            "add `[bindings.tools.{tool_name}] package = \"<id>\"` to agent '{agent_id}'"
                        )),
                    });
                }
            }
        }
    }

    // 3. Audit installed Workflow revisions (`apps/`): ensure declared agents exist.
    let builtins = nuo_protocol::SpawnCatalog::builtins();
    let workflows = match crate::app::inventory() {
        Ok(list) => list,
        Err(err_msg) => {
            issues.push(DoctorIssue {
                severity: Severity::Error,
                code: "workflow_inventory_error".into(),
                subject: "workflows".into(),
                message: err_msg,
                hint: None,
            });
            Vec::new()
        }
    };
    summary.workflows = workflows.len();
    for rev in &workflows {
        for logical in &rev.manifest.orchestration.agents {
            let effective = rev
                .manifest
                .agent_bindings
                .get(logical)
                .map(String::as_str)
                .unwrap_or(logical.as_str());
            referenced_agents.insert(effective.to_owned());
            if builtins.get(effective).is_none() && !installed_agents.contains_key(effective) {
                issues.push(DoctorIssue {
                    severity: Severity::Error,
                    code: "missing_workflow_agent".into(),
                    subject: format!("workflow/{}@{}", rev.manifest.id, &rev.digest[..12]),
                    message: format!(
                        "requires agent '{effective}' (for logical role '{logical}'), which is neither a built-in role nor installed"
                    ),
                    hint: Some(format!(
                        "install or activate agent '{effective}' before running workflow '{}'",
                        rev.manifest.id
                    )),
                });
            }
        }
    }

    // 4. Audit staged Extensions (`extensions/`) & flag orphaned `nx-*` activated members.
    let extensions = match extension::inventory() {
        Ok(list) => list,
        Err(err_msg) => {
            issues.push(DoctorIssue {
                severity: Severity::Error,
                code: "extension_inventory_error".into(),
                subject: "extensions".into(),
                message: err_msg,
                hint: None,
            });
            Vec::new()
        }
    };
    summary.extensions = extensions.len();
    let staged_ext_digests: BTreeSet<String> =
        extensions.iter().map(|e| e.digest.clone()).collect();

    for (kind, id, origin) in member_origins {
        let Some(origin) = origin else {
            continue;
        };
        if staged_ext_digests.contains(&origin.revision) {
            continue;
        }
        let still_referenced = match kind {
            Kind::Tool => referenced_tools.contains(&id),
            Kind::Agent => referenced_agents.contains(&id),
            Kind::Provider => false,
        };
        if !still_referenced {
            issues.push(DoctorIssue {
                severity: Severity::Warning,
                code: "orphaned_extension_member".into(),
                subject: format!("{}/{}", kind.as_str(), id),
                message: format!(
                    "activated from extension {}/{}@{} which is no longer staged and not referenced by any installed agent or workflow",
                    origin.extension,
                    origin.member,
                    &origin.revision[..12]
                ),
                hint: Some(format!(
                    "remove if no longer needed: `nuo-server plugin uninstall {} {id}`",
                    kind.as_str()
                )),
            });
        }
    }

    issues.sort_by(|a, b| {
        (a.severity, &a.code, &a.subject, &a.message)
            .cmp(&(b.severity, &b.code, &b.subject, &b.message))
    });
    summary.errors = issues
        .iter()
        .filter(|i| i.severity == Severity::Error)
        .count();
    summary.warnings = issues
        .iter()
        .filter(|i| i.severity == Severity::Warning)
        .count();

    DoctorReport {
        ok: summary.errors == 0,
        summary,
        issues,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nuo_host::paths::{Dirs, TestDirsGuard};

    fn sandbox() -> (TestDirsGuard, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let dirs = Dirs {
            config_dir: dir.path().join("config"),
            data_dir: dir.path().join("data"),
            state_dir: dir.path().join("state"),
            cache_dir: dir.path().join("cache"),
            runtime_dir: None,
        };
        let guard = TestDirsGuard::install(dirs);
        (guard, dir)
    }

    fn write_tool_pkg(dir: &Path, id: &str, version: &str, exports: &[&str]) {
        fs::create_dir_all(dir.join("bin")).unwrap();
        let bin = dir.join("bin").join("run");
        fs::write(&bin, "#!/bin/sh\nexit 0\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let exports_toml = exports
            .iter()
            .map(|e| format!("\"{e}\""))
            .collect::<Vec<_>>()
            .join(", ");
        fs::write(
            dir.join("tool.toml"),
            format!(
                r#"
schema_version = 1
id = "{id}"
name = "Tool {id}"
version = "{version}"
description = "Test tool"
authors = ["Test"]
runtime = "stdio"
command = ["bin/run"]

[provides]
tools = [{exports_toml}]
"#
            ),
        )
        .unwrap();
    }

    fn write_agent_pkg(dir: &Path, id: &str, body: &str) {
        fs::create_dir_all(dir).unwrap();
        fs::write(
            dir.join("agent.toml"),
            format!(
                r#"
schema_version = 5
id = "{id}"
name = "Agent {id}"
version = "1.0.0"
description = "Test agent"
authors = ["Test"]
instructions = "Read carefully."
{body}
"#
            ),
        )
        .unwrap();
    }

    #[test]
    fn doctor_reports_ok_on_healthy_graph_and_detects_missing_broken_and_ambiguous_deps() {
        let (_guard, _tmp) = sandbox();
        let tools_root = root(Kind::Tool);
        let roles_root = root(Kind::Agent);
        write_tool_pkg(
            &tools_root.join("web"),
            "web",
            "0.2.0",
            &["read_url", "search_web"],
        );
        write_agent_pkg(
            &roles_root.join("scout"),
            "scout",
            r#"
[dependencies]
tools = ["web"]
[capabilities]
tools = ["read_url"]
[bindings.tools.read_url]
package = "web"
version = "^0.2"
[permissions]
confined = true
"#,
        );

        let clean = run();
        assert!(clean.ok, "expected clean report, got: {:?}", clean.issues);
        assert_eq!(clean.summary.tools, 1);
        assert_eq!(clean.summary.agents, 1);
        assert!(clean.issues.is_empty());

        // Add second tool exporting `read_url` -> triggers duplicate export warning,
        // while `scout` stays healthy because it explicitly pinned `web`.
        write_tool_pkg(
            &tools_root.join("alt-web"),
            "alt-web",
            "1.0.0",
            &["read_url"],
        );
        let with_dup = run();
        assert!(with_dup.ok);
        assert_eq!(with_dup.summary.warnings, 1);
        assert!(
            with_dup
                .issues
                .iter()
                .any(|i| i.code == "duplicate_tool_export")
        );

        // Add an unbound agent requesting `read_url` + missing tool dependency -> errors!
        write_agent_pkg(
            &roles_root.join("unbound"),
            "unbound",
            r#"
[dependencies]
tools = ["ghost"]
[capabilities]
tools = ["read_url"]
[permissions]
confined = true
"#,
        );
        let broken = run();
        assert!(!broken.ok);
        assert!(
            broken
                .issues
                .iter()
                .any(|i| i.code == "missing_tool_dependency" && i.subject == "agent/unbound")
        );
        assert!(
            broken
                .issues
                .iter()
                .any(|i| i.code == "ambiguous_tool_for_agent" && i.subject == "agent/unbound")
        );
    }

    #[test]
    fn doctor_detects_missing_workflow_agent() {
        let (_guard, _tmp) = sandbox();
        let src = tempfile::tempdir().unwrap();
        fs::write(
            src.path().join("plugin.toml"),
            r#"
schema_version = 1
id = "need-missing"
name = "Needs Missing"
version = "1.0.0"
description = "Test"
authors = ["Test"]

[orchestration]
abi = 2
state_version = 1
strategy = "pipeline"
roles = ["nonexistent-role"]

[[actions]]
id = "status"
title = "Status"
operation = "status"
"#,
        )
        .unwrap();
        crate::app::command("install", src.path().to_str().unwrap()).unwrap();
        let report = run();
        assert!(!report.ok);
        assert!(
            report
                .issues
                .iter()
                .any(|i| i.code == "missing_workflow_agent")
        );
    }

    #[test]
    fn tool_upgrade_preflight_blocks_breaking_semver_and_removed_exports() {
        let (_guard, _tmp) = sandbox();
        let tools_root = root(Kind::Tool);
        let roles_root = root(Kind::Agent);
        write_tool_pkg(
            &tools_root.join("web"),
            "web",
            "0.2.0",
            &["read_url", "search_web"],
        );
        write_agent_pkg(
            &roles_root.join("scout"),
            "scout",
            r#"
[dependencies]
tools = ["web"]
[capabilities]
tools = ["read_url", "search_web"]
[bindings.tools.read_url]
package = "web"
version = "^0.2"
[permissions]
confined = true
"#,
        );

        // Compatible patch upgrade (0.2.1 exporting same tools) succeeds.
        let stage_ok = tempfile::tempdir().unwrap();
        let ok_dir = stage_ok.path().join("web");
        write_tool_pkg(
            &ok_dir,
            "web",
            "0.2.1",
            &["read_url", "search_web", "extra"],
        );
        let ok_pkg = inspect(&ok_dir, Kind::Tool, "web").unwrap();
        assert!(check_tool_upgrade_compatibility(&tools_root.join("web"), &ok_pkg).is_ok());

        // Breaking SemVer upgrade (0.3.0 violates ^0.2) is rejected.
        let stage_semver = tempfile::tempdir().unwrap();
        let semver_dir = stage_semver.path().join("web");
        write_tool_pkg(&semver_dir, "web", "0.3.0", &["read_url", "search_web"]);
        let semver_pkg = inspect(&semver_dir, Kind::Tool, "web").unwrap();
        let err =
            check_tool_upgrade_compatibility(&tools_root.join("web"), &semver_pkg).unwrap_err();
        assert!(err.contains("incompatible upgrade"), "got: {err}");
        assert!(err.contains("scout"), "got: {err}");

        // Dropping an exported tool required by a dependent agent is rejected even at 0.2.2.
        let stage_drop = tempfile::tempdir().unwrap();
        let drop_dir = stage_drop.path().join("web");
        write_tool_pkg(&drop_dir, "web", "0.2.2", &["read_url"]);
        let drop_pkg = inspect(&drop_dir, Kind::Tool, "web").unwrap();
        let err = check_tool_upgrade_compatibility(&tools_root.join("web"), &drop_pkg).unwrap_err();
        assert!(err.contains("search_web"), "got: {err}");
    }
}
