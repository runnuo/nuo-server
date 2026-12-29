#[derive(Debug, Default)]
pub(super) struct ServerCli {
    pub(super) port: Option<u16>,
    pub(super) public: bool,
    pub(super) no_local_auth: bool,
    pub(super) zero_tcp: bool,
    pub(super) idle_exit_minutes: Option<u64>,
    pub(super) shutdown_grace_secs: Option<u64>,
    pub(super) show_help: bool,
    pub(super) show_version: bool,
}

pub(super) fn parse_args(args: &[String]) -> Result<ServerCli, String> {
    let mut cli = ServerCli::default();
    let options = match args {
        [cmd, options @ ..] if cmd == "run" => options,
        _ => args,
    };
    let mut iter = options.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                cli.show_help = true;
                return Ok(cli);
            }
            "-V" | "--version" => {
                cli.show_version = true;
                return Ok(cli);
            }
            "--port" | "-p" => {
                let raw = iter
                    .next()
                    .ok_or_else(|| "--port requires a numeric port".to_string())?;
                cli.port = Some(
                    raw.parse::<u16>()
                        .map_err(|_| format!("invalid --port value '{raw}'"))?,
                );
            }
            "--public" => cli.public = true,
            "--no-local-auth" => cli.no_local_auth = true,
            "--zero-tcp" => cli.zero_tcp = true,
            "--idle-exit" => {
                let raw = iter
                    .next()
                    .ok_or_else(|| "--idle-exit requires minutes (0 = disabled)".to_string())?;
                cli.idle_exit_minutes = Some(
                    raw.parse::<u64>()
                        .map_err(|_| format!("invalid --idle-exit value '{raw}'"))?,
                );
            }
            "--grace" => {
                let raw = iter
                    .next()
                    .ok_or_else(|| "--grace requires seconds".to_string())?;
                cli.shutdown_grace_secs = Some(
                    raw.parse::<u64>()
                        .map_err(|_| format!("invalid --grace value '{raw}'"))?,
                );
            }
            other => {
                return Err(format!("unknown argument '{other}'"));
            }
        }
    }
    Ok(cli)
}

pub(super) fn help_text() -> &'static str {
    r#"nuo-server — headless Nuo agent runtime and Wire API host

USAGE:
  nuo-server [run] [OPTIONS]     Run in the foreground
  nuo-server update [--check] [VERSION]
  nuo-server storage status           Inspect journal and backup logical sizes (JSON)
  nuo-server storage compact          Checkpoint sessions with the daemon stopped (JSON)
  nuo-server app check DIR            Validate an import-free application
  nuo-server app decide DIR           Evaluate a JSON event from stdin without executing actions
  nuo-server app install DIR          Stage a version by digest without activating it
  nuo-server app uninstall DIGEST     Remove code and preserve schedule data
  nuo-server schedule list            Configured and archived schedules (JSON)
  nuo-server schedule show ID         Recent outcomes and reports (JSON)
  nuo-server schedule snapshot ID     Export a paused plan, ledger and owner decisions (JSON)
  nuo-server schedule review ID       Review team proposals and their references (JSON)
  nuo-server schedule approve ID REF  Approve a proposal by its full reference
  nuo-server schedule reject ID REF   Reject a proposal by its full reference
  nuo-server schedule revoke ID REF   Revoke approval by its full reference
  nuo-server schedule feedback ID     List findings and feedback references (JSON)
  nuo-server schedule feedback ID REF useful|irrelevant|disputed|clear
  nuo-server schedule agenda ID       List patrol agenda items and references (JSON)
  nuo-server schedule agenda ID REF approve|reject|stop|clear
  nuo-server schedule strategy ID     Review milestones and proposed changes (JSON)
  nuo-server schedule strategy ID REF approve|reject|clear
  nuo-server schedule strategy ID REF helpful|mistake|unrate   Rate an applied change
  nuo-server schedule emit TOPIC EVENT_ID   Signal a configured event topic
  nuo-server schedule inbox           Unacknowledged schedule alerts (JSON)
  nuo-server schedule ack ID ATTEMPT  Acknowledge alerts through this run
  nuo-server --print-discovery-path
  nuo-server --print-data-path
  nuo-server --print-protocol-version
  nuo-server plugin init DIR --kind extension|workflow|provider|agent|tool-stdio [--id ID] [--sdk-path PATH]
  nuo-server plugin verify DIR [--dependency DIR]... [--cases FILE] [--artifact DIR]
  nuo-server plugin test DIR --hook NAME --input JSON
  nuo-server plugin activate DIGEST GROUP ID            Install one staged member without granting trust
  nuo-server plugin switch PLAN FROM TO [--apply]         Check or switch a paused workflow by digest
  nuo-server plugin draft DIGEST PLAN SESSION             Print paused TOML
  nuo-server plugin uninstall revision DIGEST [--json]
  nuo-server plugin tools DIR [CAPABILITY]               Index local tool sources
  nuo-server plugin check DIR
  nuo-server plugin doctor [--json]                       Audit installed plugin dependencies, bindings and collisions
  nuo-server plugin pack DIR [--out DEST]
  nuo-server plugin list [--json]                         (local IPC)
  nuo-server plugin install DIR [--isolated] [--force] [--json]
      --isolated    Accept only a standalone isolated-stdio tool. Requires separate approval.
  nuo-server plugin uninstall KIND ID [--force] [--json]
  nuo-server plugin reload KIND [--json]
  nuo-server plugin approve|revoke KIND ID [--json]

OPTIONS:
  -p, --port <PORT>          Bind TCP/WebSocket listener on PORT (or NUO_PORT)
      --public               Bind 0.0.0.0 with mandatory bearer authentication
      --no-local-auth        Disable loopback bearer token requirement
      --zero-tcp             Disable TCP listener (local UDS/IPC only)
      --idle-exit <MINUTES>  Exit after MINUTES of idleness (0 = never, default)
      --grace <SECONDS>      Graceful shutdown drain budget in seconds
  -V, --version              Print version
  -h, --help                 Print help
"#
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn project_scaffolding_is_not_a_daemon_command() {
        assert!(parse_args(&["init".into()]).is_err());
        assert!(parse_args(&["run".into(), "init".into()]).is_err());
    }

    #[test]
    fn deployment_lifecycle_is_not_a_daemon_command() {
        assert!(parse_args(&["service".into()]).is_err());
        assert!(parse_args(&["service".into(), "restart".into()]).is_err());
        assert!(parse_args(&["--print-systemd-unit".into(), "service".into()]).is_err());
    }
}
