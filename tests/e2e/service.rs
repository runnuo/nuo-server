//! A sandbox must never forward operator commands to the real user supervisor.
use std::process::Command;

#[test]
fn sandbox_refuses_service_operations() -> std::io::Result<()> {
    let _serial = crate::support::serial();
    for verb in ["install", "uninstall", "start", "stop", "restart", "status"] {
        let output = Command::new(super::server_binary())
            .args(["service", verb])
            .env("NUO_HOME", std::env::temp_dir())
            .env("PATH", "")
            .output()?;
        assert!(!output.status.success(), "{verb}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("NUO_HOME"),
            "{verb}"
        );
    }
    Ok(())
}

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
