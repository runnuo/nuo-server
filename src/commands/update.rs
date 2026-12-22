//! `nuo-server update [--check] [VERSION]` — self-update the `nuo-server`
//! binary without touching service lifecycle (`ADR-0001`).

use nuo_host::update::{self, UpdateAction, UpdateTarget, manifest::Component};

const HELP: &str = "\
nuo-server update — check for and install a newer nuo-server release

USAGE:
  nuo-server update [VERSION]     Download, verify, and atomically replace nuo-server
  nuo-server update --check       Check whether a newer release exists without modifying disk

NOTES:
  • Replaces only the `nuo-server` binary; never starts or restarts the service.
  • After installing, restart your supervisor (e.g. `systemctl --user restart nuo-server.service`).
  • Alias: `nuo-server upgrade`
";

enum Parsed {
    Help,
    Action(UpdateAction),
}

fn parse(args: &[String]) -> Result<Parsed, String> {
    if args
        .iter()
        .any(|arg| matches!(arg.as_str(), "-h" | "--help"))
    {
        return Ok(Parsed::Help);
    }
    let mut check = false;
    let mut version: Option<String> = None;
    for arg in args {
        match arg.as_str() {
            "--check" => check = true,
            "--version" | "-V" => {
                return Err(
                    "--version: `nuo-server update` takes a target version positionally, \
                     e.g. `nuo-server update 0.1.0`"
                        .into(),
                );
            }
            s if s.starts_with("--check=") => {
                return Err("--check: does not take a value".into());
            }
            s if s.starts_with('-') => {
                return Err(format!(
                    "unexpected argument '{s}' found for 'nuo-server update'"
                ));
            }
            s => {
                if version.is_some() {
                    return Err(format!(
                        "nuo-server update accepts a single target version, got '{s}'"
                    ));
                }
                version = Some(s.to_string());
            }
        }
    }
    if check && version.is_some() {
        return Err(
            "nuo-server update: --check and a target version are mutually exclusive".into(),
        );
    }
    if check {
        Ok(Parsed::Action(UpdateAction::Check))
    } else {
        Ok(Parsed::Action(UpdateAction::Install { version }))
    }
}

/// Entry point for `nuo-server update` / `nuo-server upgrade`.
pub fn run(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    let parsed = match parse(args) {
        Ok(parsed) => parsed,
        Err(error) => {
            eprintln!("nuo-server: {error}\n\nRun 'nuo-server update --help' for usage.");
            std::process::exit(2);
        }
    };
    let action = match parsed {
        Parsed::Help => {
            print!("{HELP}");
            return Ok(());
        }
        Parsed::Action(action) => action,
    };

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    rt.block_on(execute(action))
}

async fn execute(action: UpdateAction) -> Result<(), Box<dyn std::error::Error>> {
    let target = UpdateTarget::for_component(Component::Server, env!("CARGO_PKG_VERSION"));
    match action {
        UpdateAction::Check => {
            let outcome = update::check_latest(&target).await?;
            if outcome.update_available {
                println!(
                    "nuo-server {} is available (installed: {})",
                    outcome.latest, outcome.current
                );
                if outcome.protocol_changed {
                    println!(
                        "  note: Wire protocol changes from {} to {}; update `nuo` CLI clients together",
                        nuo_protocol::PROTOCOL_VERSION,
                        outcome.latest_protocol
                    );
                }
                println!("  run `nuo-server update` to install it");
            } else {
                println!("nuo-server {} is up to date", outcome.current);
            }
        }
        UpdateAction::Install { version } => {
            let outcome = update::install_release(&target, version.as_deref()).await?;
            if outcome.already_current {
                println!(
                    "nuo-server {} is already installed; nothing to do",
                    outcome.installed
                );
            } else {
                println!(
                    "  restart the service to activate: systemctl --user restart nuo-server.service"
                );
                if outcome.protocol_changed {
                    println!(
                        "  note: Wire protocol changed ({} -> {}); update your `nuo` CLI clients (`nuo update`)",
                        nuo_protocol::PROTOCOL_VERSION,
                        outcome.protocol
                    );
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| (*item).to_string()).collect()
    }

    #[test]
    fn parses_default_check_version_and_help() {
        assert!(matches!(
            parse(&s(&[])),
            Ok(Parsed::Action(UpdateAction::Install { version: None }))
        ));
        assert!(matches!(
            parse(&s(&["--check"])),
            Ok(Parsed::Action(UpdateAction::Check))
        ));
        assert!(matches!(
            parse(&s(&["0.1.0"])),
            Ok(Parsed::Action(UpdateAction::Install {
                version: Some(ref v)
            })) if v == "0.1.0"
        ));
        assert!(matches!(parse(&s(&["--help"])), Ok(Parsed::Help)));
    }

    #[test]
    fn rejects_conflicting_or_unknown_flags() {
        assert!(parse(&s(&["--check", "0.1.0"])).is_err());
        assert!(parse(&s(&["--version"])).is_err());
        assert!(parse(&s(&["--unknown"])).is_err());
        assert!(parse(&s(&["0.1.0", "0.2.0"])).is_err());
    }
}
