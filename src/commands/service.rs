//! Host-only supervisor registration and lifecycle. Never exposed over Wire.
pub fn run(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    if matches!(args, [arg] if matches!(arg.as_str(), "-h" | "--help")) {
        println!(
            "nuo-server service <install|uninstall|start|stop|restart|status> (Linux systemd --user)"
        );
        return Ok(());
    }
    ensure_production_instance()?;
    #[cfg(not(target_os = "linux"))]
    return Err("service management in this build requires Linux systemd".into());
    #[cfg(target_os = "linux")]
    match args {
        [verb] => match verb.as_str() {
            "install" => linux_install(),
            "uninstall" => linux_uninstall(),
            "start" => linux_start(),
            "stop" => linux_stop_unit(),
            "restart" => linux_restart(),
            "status" => {
                ensure_systemctl()?;
                print!(
                    "{}",
                    systemctl_output(&[
                        "show",
                        "--property=Id,LoadState,UnitFileState,ActiveState,SubState,MainPID,Result",
                        SOCKET_UNIT,
                        SERVICE_UNIT
                    ])?
                );
                Ok(())
            }
            _ => Err("expected service install|uninstall|start|stop|restart|status".into()),
        },
        _ => Err("expected one service operation".into()),
    }
}

use std::path::{Path, PathBuf};
use std::process::Command;

#[cfg(target_os = "linux")]
const SOCKET_UNIT: &str = "nuo-server.socket";
#[cfg(target_os = "linux")]
const SERVICE_UNIT: &str = "nuo-server.service";

#[cfg(target_os = "linux")]
fn linux_install() -> Result<(), Box<dyn std::error::Error>> {
    ensure_systemctl()?;
    let directory = unit_dir()?;
    std::fs::create_dir_all(&directory)?;

    let units = [
        (
            directory.join(SERVICE_UNIT),
            render_systemd_unit("service")?,
        ),
        (directory.join(SOCKET_UNIT), render_systemd_unit("socket")?),
    ];
    for (path, unit) in &units {
        if registration_exists(path)? && std::fs::read_to_string(path)? != *unit {
            return Err(
                format!("refusing to replace a different unit at {}", path.display()).into(),
            );
        }
    }
    for (path, unit) in &units {
        nuo_host::fsutil::atomic_write_bytes(path, unit.as_bytes())?;
    }
    systemctl(&["daemon-reload"])?;
    systemctl(&["enable", "--now", SOCKET_UNIT])?;
    Ok(())
}

/// Only remove the regular files written by service install. A missing file
/// is normal on a retry or after a partially completed installation.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn registration_exists(path: &Path) -> Result<bool, Box<dyn std::error::Error>> {
    match path.symlink_metadata() {
        Ok(metadata) if metadata.is_file() => Ok(true),
        Ok(_) => Err(format!(
            "refusing to remove non-regular registration {}",
            path.display()
        )
        .into()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

#[cfg(target_os = "linux")]
fn linux_uninstall() -> Result<(), Box<dyn std::error::Error>> {
    let directory = unit_dir()?;
    let socket = directory.join(SOCKET_UNIT);
    let service = directory.join(SERVICE_UNIT);
    let has_socket = registration_exists(&socket)?;
    let has_service = registration_exists(&service)?;
    if !has_socket && !has_service {
        return Ok(());
    }
    if has_socket && std::fs::read_to_string(&socket)? != render_systemd_unit("socket")? {
        return Err("refusing to unregister a different socket".into());
    }
    // The checkout can finish removal after the installed binary was lost.
    // Require the entire original unit, including the selected prefix.
    let expected = match std::env::var_os("NUO_MISSING_SERVER") {
        Some(path) => {
            let path = PathBuf::from(path);
            if !path.is_absolute()
                || !path.ends_with("bin/nuo-server")
                || registration_exists(&path)?
            {
                return Err("expected a missing absolute bin/nuo-server path".into());
            }
            render_service_for(&path, SERVICE_TEMPLATE)?
        }
        None => render_systemd_unit("service")?,
    };
    if has_service && std::fs::read_to_string(&service)? != expected {
        return Err("refusing to unregister a different service".into());
    }
    ensure_systemctl()?;
    // A temporary XDG_CONFIG_HOME must never stop a different user's
    // manager registration or a package-managed unit with the same name.
    let mut registered = Vec::new();
    for (present, unit, path) in [
        (has_socket, SOCKET_UNIT, socket),
        (has_service, SERVICE_UNIT, service),
    ] {
        if !present {
            continue;
        }
        let fragment = systemctl_output(&["show", "--property=FragmentPath", "--value", unit])?;
        if !fragment.trim().is_empty() && Path::new(fragment.trim()) != path {
            return Err("refusing to unregister another installation".into());
        }
        registered.push((unit, path));
    }
    for (unit, _) in &registered {
        systemctl(&["stop", unit])?;
    }
    for (unit, _) in &registered {
        systemctl(&["disable", unit])?;
    }
    for (_, path) in registered {
        std::fs::remove_file(path)?;
    }
    systemctl(&["daemon-reload"])?;
    Ok(())
}

#[cfg(target_os = "linux")]
fn linux_start() -> Result<(), Box<dyn std::error::Error>> {
    ensure_systemctl()?;
    let already_active = systemctl_is_active(SERVICE_UNIT);
    systemctl(&["start", SERVICE_UNIT]).map_err(|error| {
        format!("{error}\n  • install the unit first with `nuo-server service install`")
    })?;
    if already_active {
        eprintln!("nuo-server: {SERVICE_UNIT} is already running.");
    } else {
        eprintln!("nuo-server: started {SERVICE_UNIT}.");
    }
    Ok(())
}

/// Stop the supervisor-owned service.
#[cfg(target_os = "linux")]
fn linux_stop_unit() -> Result<(), Box<dyn std::error::Error>> {
    systemctl(&["stop", SOCKET_UNIT, SERVICE_UNIT])?;
    Ok(())
}

#[cfg(target_os = "linux")]
fn linux_restart() -> Result<(), Box<dyn std::error::Error>> {
    ensure_systemctl()?;
    systemctl(&["restart", SERVICE_UNIT]).map_err(|error| {
        format!("{error}\n  • install the unit first with `nuo-server service install`")
    })?;
    eprintln!("nuo-server: restarted {SERVICE_UNIT}.");
    Ok(())
}

/// Supervisor verbs manage the per-user production instance. A `NUO_HOME`
/// sandbox is an isolated foreground server; delegating it to systemd would
/// start, stop, or reconfigure the production unit instead.
fn ensure_production_instance() -> Result<(), Box<dyn std::error::Error>> {
    if std::env::var_os("NUO_HOME").is_some_and(|value| !value.is_empty()) {
        Err(
            "`nuo-server service` supervisor verbs manage the per-user production instance; a NUO_HOME sandbox is isolated.\n  \
             • Run `nuo-server` in the sandbox foreground instead."
                .into(),
        )
    } else {
        Ok(())
    }
}

#[cfg(target_os = "linux")]
fn ensure_systemctl() -> Result<(), Box<dyn std::error::Error>> {
    if find_in_path("systemctl").is_none() {
        return Err(
            "`systemctl` was not found on PATH; a systemd user manager is required.\n  \
             • Run `nuo-server` in the foreground under your supervisor instead."
                .into(),
        );
    }
    let reachable = Command::new("systemctl")
        .args(["--user", "show-environment"])
        .output()
        .is_ok_and(|output| output.status.success());
    if !reachable {
        return Err("no systemd user manager is reachable for this session.\n  \
             • Run `nuo-server` in the foreground under your supervisor instead."
            .into());
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn unit_dir() -> Result<PathBuf, Box<dyn std::error::Error>> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
        .ok_or("could not resolve the user configuration directory (HOME is unset)")?;
    if !base.is_absolute() {
        return Err(format!(
            "the user configuration directory must be absolute, got {}",
            base.display()
        )
        .into());
    }
    Ok(base.join("systemd").join("user"))
}

fn find_in_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    for directory in std::env::split_paths(&path) {
        let candidate = directory.join(name);
        if is_executable(&candidate) {
            return Some(candidate);
        }
    }
    None
}

fn is_executable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        path.metadata()
            .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        path.is_file()
    }
}

#[cfg(target_os = "linux")]
fn systemctl_is_active(unit: &str) -> bool {
    Command::new("systemctl")
        .args(["--user", "is-active", "--quiet", unit])
        .output()
        .is_ok_and(|output| output.status.success())
}

#[cfg(target_os = "linux")]
fn systemctl(args: &[&str]) -> Result<(), String> {
    systemctl_output(args).map(drop)
}

#[cfg(target_os = "linux")]
fn systemctl_output(args: &[&str]) -> Result<String, String> {
    let output = Command::new("systemctl")
        .arg("--user")
        .args(args)
        .output()
        .map_err(|error| format!("could not run systemctl --user: {error}"))?;
    if output.status.success() {
        return String::from_utf8(output.stdout).map_err(|error| error.to_string());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    Err(format!(
        "systemctl --user {} failed ({}): {}",
        args.join(" "),
        output.status,
        stderr.trim()
    ))
}

const SERVICE_TEMPLATE: &str = include_str!("../../deploy/systemd/nuo-server.service");

/// Render a shipped systemd unit with this binary's absolute path.
///
/// The service installer and unit printer share this single renderer.
pub(crate) fn render_systemd_unit(name: &str) -> Result<String, String> {
    if !cfg!(target_os = "linux") {
        return Err(
            "systemd units are Linux-only; use a foreground process or a platform supervisor"
                .to_string(),
        );
    }
    let template = match name {
        "service" => SERVICE_TEMPLATE,
        "socket" => return Ok(include_str!("../../deploy/systemd/nuo-server.socket").to_owned()),
        other => return Err(format!("unknown systemd unit '{other}'")),
    };
    let executable = std::env::current_exe()
        .map_err(|error| format!("could not resolve the server executable: {error}"))?;
    render_service_for(&executable, template)
}

fn render_service_for(executable: &std::path::Path, template: &str) -> Result<String, String> {
    let executable = executable
        .to_str()
        .ok_or_else(|| "server executable path is not valid UTF-8".to_string())?;
    if executable.chars().any(|character| {
        character.is_whitespace() || matches!(character, '%' | ';' | '"' | '\'' | '\\' | '#')
    }) {
        return Err(format!(
            "server executable path contains characters that cannot be written as an unquoted systemd ExecStart: {executable}"
        ));
    }
    let rendered = template.replace(
        "ExecStart=%h/.local/bin/nuo-server",
        &format!("ExecStart={executable}"),
    );
    if rendered == template {
        return Err("the service unit template is missing its ExecStart placeholder".to_string());
    }
    Ok(rendered)
}
