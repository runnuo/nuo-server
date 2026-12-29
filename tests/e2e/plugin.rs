//! CLI/plugin boundary: plugin administration belongs to the server control plane.

#[test]
fn server_owns_plugin_commands() -> crate::support::Result<()> {
    let _serial = crate::support::serial();
    let sandbox = crate::support::Sandbox::new()?;
    let cli = crate::support::binary_path()?;
    let host = super::server_binary();
    let help = sandbox.command(&host).args(["run", "--help"]).output()?;
    assert!(help.status.success());
    let server = super::start(&sandbox, &cli)?;
    for cmd in ["plugin", "server", "service"] {
        let output = sandbox.command(&cli).args([cmd, "list"]).output()?;
        assert_eq!(output.status.code(), Some(2));
    }
    let plugin = |args: &[&str]| -> crate::support::Result<Vec<u8>> {
        let output = sandbox.command(&host).arg("plugin").args(args).output()?;
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(output.stdout)
    };
    plugin(&[
        "init",
        "nuo-ext-demo",
        "--kind",
        "extension",
        "--id",
        "demo",
    ])?;
    let checked: serde_json::Value = serde_json::from_slice(&plugin(&["check", "nuo-ext-demo"])?)?;
    assert_eq!(checked["provides"]["agents"][0], "demo");
    assert_eq!(checked["provides"]["workflows"][0], "demo");
    plugin(&["pack", "nuo-ext-demo", "--out", "dist"])?;
    let verified: serde_json::Value = serde_json::from_slice(&plugin(&[
        "verify",
        "nuo-ext-demo",
        "--artifact",
        "dist/demo",
        "--cases",
        "nuo-ext-demo/cases.json",
    ])?)?;
    assert_eq!(verified["ok"], true);
    assert_eq!(verified["package"], checked);
    assert_eq!(verified["cases"], 2);
    let failure = sandbox
        .command(&host)
        .args([
            "plugin",
            "verify",
            "nuo-ext-demo",
            "--artifact",
            "nuo-ext-demo",
        ])
        .output()?;
    assert!(!failure.status.success());
    let diagnostic: serde_json::Value = serde_json::from_slice(&failure.stdout)?;
    assert_eq!(diagnostic["errors"][0]["stage"], "artifact");
    let digest = checked["digest"].as_str().unwrap();
    plugin(&["install", "nuo-ext-demo"])?;
    plugin(&["activate", digest, "agents", "demo"])?;
    plugin(&["activate", digest, "workflows", "demo"])?;
    let current: nuo_protocol::PluginInventory =
        serde_json::from_slice(&plugin(&["list", "--json"])?)?;
    assert_eq!(current.extensions[0].digest, digest);
    let workflow = current
        .bundles
        .iter()
        .find(|r| r.manifest.id == "demo")
        .unwrap();
    plugin(&["uninstall", "revision", digest])?;
    plugin(&["uninstall", "revision", &workflow.digest])?;
    plugin(&[
        "uninstall",
        "agent",
        &current
            .entries
            .iter()
            .find(|e| e.origin.as_ref().is_some_and(|o| o.revision == digest))
            .unwrap()
            .id,
    ])?;
    plugin(&["init", "demo-role", "--kind", "role"])?;
    plugin(&["install", "demo-role"])?;
    plugin(&["reload", "role"])?;
    let installed = || -> crate::support::Result<bool> {
        let inventory: serde_json::Value = serde_json::from_slice(&plugin(&["list", "--json"])?)?;
        Ok(inventory["entries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["kind"] == "role" && item["id"] == "demo-role"))
    };
    assert!(installed()?);
    plugin(&["uninstall", "role", "demo-role"])?;
    assert!(!installed()?);
    plugin(&["init", "demo-agent", "--kind", "agent"])?;
    plugin(&["check", "demo-agent"])?;
    plugin(&["install", "demo-agent"])?;
    plugin(&["reload", "agent"])?;
    assert!(
        sandbox
            .config_dir()
            .join("roles/demo-agent/agent.toml")
            .is_file()
    );
    plugin(&["uninstall", "agent", "demo-agent"])?;
    plugin(&["init", "demo-tools", "--kind", "tool-stdio"])?;
    let catalog: serde_json::Value = serde_json::from_slice(&plugin(&["tools", "."])?)?;
    assert!(catalog["demo-tools"]["tools"].is_array());
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&plugin(&["tools", ".", "unavailable"])?)?,
        serde_json::json!({})
    );
    super::stop(server);
    Ok(())
}

#[test]
fn plugin_doctor_and_breaking_tool_upgrade_guard() -> crate::support::Result<()> {
    let _serial = crate::support::serial();
    let sandbox = crate::support::Sandbox::new()?;
    let cli = crate::support::binary_path()?;
    let host = super::server_binary();
    let server = super::start(&sandbox, &cli)?;

    let make_tool = |root: &std::path::Path, id: &str, version: &str, exports: &[&str]| {
        let dir = root.join(id);
        sandbox.write_file(&dir.join("bin/run"), "#!/bin/sh\nexit 0\n")?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(dir.join("bin/run"), std::fs::Permissions::from_mode(0o755))?;
        }
        let exports_toml = exports
            .iter()
            .map(|e| format!("\"{e}\""))
            .collect::<Vec<_>>()
            .join(", ");
        sandbox.write_file(
            &dir.join("tool.toml"),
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
        )?;
        crate::support::Result::Ok(dir)
    };

    let v1 = make_tool(
        &sandbox.home().join("stage1"),
        "web",
        "0.2.0",
        &["read_url", "search_web"],
    )?;
    let agent_dir = sandbox.home().join("stage1/scout");
    sandbox.write_file(
        &agent_dir.join("agent.toml"),
        r#"
schema_version = 5
id = "scout"
name = "Scout"
version = "1.0.0"
description = "Test scout"
authors = ["Test"]
instructions = "Read URLs."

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
    )?;

    for path in [&v1, &agent_dir] {
        let out = sandbox
            .command(&host)
            .args(["plugin", "install", path.to_str().unwrap()])
            .output()?;
        assert!(
            out.status.success(),
            "install failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    // 1. Healthy graph passes `plugin doctor --json`.
    let doctor_ok = sandbox
        .command(&host)
        .args(["plugin", "doctor", "--json"])
        .output()?;
    assert!(
        doctor_ok.status.success(),
        "doctor failed on healthy install: {}",
        String::from_utf8_lossy(&doctor_ok.stdout)
    );
    let report: serde_json::Value = serde_json::from_slice(&doctor_ok.stdout)?;
    assert_eq!(report["ok"], true);
    assert_eq!(report["summary"]["tools"], 1);
    assert_eq!(report["summary"]["agents"], 1);

    // 2. Breaking major/minor upgrade (0.3.0 violates ^0.2) is refused even with --force.
    let v_break = make_tool(
        &sandbox.home().join("stage2"),
        "web",
        "0.3.0",
        &["read_url", "search_web"],
    )?;
    let rejected = sandbox
        .command(&host)
        .args(["plugin", "install", v_break.to_str().unwrap(), "--force"])
        .output()?;
    assert!(
        !rejected.status.success(),
        "breaking upgrade must be rejected"
    );
    let err_text = format!(
        "{}{}",
        String::from_utf8_lossy(&rejected.stdout),
        String::from_utf8_lossy(&rejected.stderr)
    );
    assert!(
        err_text.contains("incompatible upgrade") && err_text.contains("scout"),
        "expected incompatible upgrade message, got: {err_text}"
    );

    // 3. Compatible patch upgrade (0.2.1 preserving exports) succeeds with --force.
    let v_ok = make_tool(
        &sandbox.home().join("stage3"),
        "web",
        "0.2.1",
        &["read_url", "search_web"],
    )?;
    let upgraded = sandbox
        .command(&host)
        .args(["plugin", "install", v_ok.to_str().unwrap(), "--force"])
        .output()?;
    assert!(
        upgraded.status.success(),
        "compatible upgrade failed: {}",
        String::from_utf8_lossy(&upgraded.stderr)
    );

    // 4. Installing a colliding tool + unbound agent triggers `plugin doctor` failure.
    let alt = make_tool(
        &sandbox.home().join("stage4"),
        "alt-web",
        "1.0.0",
        &["read_url"],
    )?;
    let unbound = sandbox.home().join("stage4/unbound");
    sandbox.write_file(
        &unbound.join("agent.toml"),
        r#"
schema_version = 5
id = "unbound"
name = "Unbound"
version = "1.0.0"
description = "Unbound agent"
authors = ["Test"]
instructions = "Read."

[capabilities]
tools = ["read_url"]

[permissions]
confined = true
"#,
    )?;
    for path in [&alt, &unbound] {
        let out = sandbox
            .command(&host)
            .args(["plugin", "install", path.to_str().unwrap()])
            .output()?;
        assert!(out.status.success());
    }

    let doctor_fail = sandbox
        .command(&host)
        .args(["plugin", "doctor", "--json"])
        .output()?;
    assert!(
        !doctor_fail.status.success(),
        "doctor must exit non-zero on ambiguous unbound tool collision"
    );
    let fail_report: serde_json::Value = serde_json::from_slice(&doctor_fail.stdout)?;
    assert_eq!(fail_report["ok"], false);
    let codes: Vec<&str> = fail_report["issues"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|i| i["code"].as_str())
        .collect();
    assert!(codes.contains(&"duplicate_tool_export"));
    assert!(codes.contains(&"ambiguous_tool_for_agent"));

    super::stop(server);
    Ok(())
}
