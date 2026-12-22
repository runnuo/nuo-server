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
    super::stop(server);
    Ok(())
}
