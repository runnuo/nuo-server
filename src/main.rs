//! Standalone `nuo-server` binary — headless agent runtime and Wire API host.
//!
//! Runs in the foreground by default so `systemd --user`, Docker, and container
//! supervisors own its process lifecycle directly without hidden background forks.
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic))]

#[cfg(target_os = "linux")]
mod activation;
mod cli;
mod commands;
use cli::{ServerCli, help_text, parse_args};
use commands::{plugin, service};
use std::sync::Arc;
use std::time::Duration;

use nuo_protocol::AgentRoleProfile;
use nuo_server::{composition::provider_registry, daemon::host, transport::serve};
use nuo_wire_server::serve_discovery;
use tracing_appender::non_blocking::WorkerGuard;
use tracing_subscriber::EnvFilter;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

const WORKER_STACK_BYTES: usize = 8 * 1024 * 1024;

fn init_tracing() -> Option<WorkerGuard> {
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("info,hyper=warn,rustls=warn"));
    let stderr_layer = tracing_subscriber::fmt::layer()
        .with_target(true)
        .with_writer(std::io::stderr);
    let log_dir = nuo_host::paths::get().log_dir();
    if std::fs::create_dir_all(&log_dir).is_ok() {
        let appender = nuo_server::daemon::log_rotate::server_log(log_dir);
        let (non_blocking, guard) = tracing_appender::non_blocking(appender);
        let file_layer = tracing_subscriber::fmt::layer()
            .with_ansi(false)
            .with_target(true)
            .with_writer(non_blocking);
        let _ = tracing_subscriber::registry()
            .with(filter)
            .with(stderr_layer)
            .with(file_layer)
            .try_init();
        Some(guard)
    } else {
        let _ = tracing_subscriber::registry()
            .with(filter)
            .with(stderr_layer)
            .try_init();
        None
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.as_slice() {
        [cmd, op, dir, rest @ ..] if cmd == "plugin" && op == "init" => {
            return nuo_plugin_host::author::init(dir.as_ref(), rest);
        }
        [cmd, op, dir, rest @ ..] if cmd == "plugin" && op == "test" => {
            return nuo_plugin_host::author::test(dir.as_ref(), rest);
        }
        [cmd, help] if cmd == "plugin" && matches!(help.as_str(), "--help" | "-h") => {
            print!("{}", help_text());
            return Ok(());
        }
        [cmd, op, dir] if cmd == "plugin" && op == "pack" => {
            let out = std::path::Path::new("dist");
            println!(
                "{}",
                nuo_plugin_host::lifecycle::pack(dir.as_ref(), Some(out))?
            );
            return Ok(());
        }

        [cmd, op, src, out, dest] if cmd == "plugin" && op == "pack" && out == "--out" => {
            println!(
                "{}",
                nuo_plugin_host::lifecycle::pack(src.as_ref(), Some(dest.as_ref()))?
            );
            return Ok(());
        }
        [cmd, op, src] if cmd == "plugin" && op == "check" => {
            println!("{}", nuo_plugin_host::lifecycle::pack(src.as_ref(), None)?);
            return Ok(());
        }
        [cmd, rest @ ..] if cmd == "plugin" => return plugin::run(rest),
        [cmd, rest @ ..] if cmd == "service" => return service::run(rest),
        [cmd] if cmd == "--print-protocol-version" => {
            println!("{}", nuo_protocol::PROTOCOL_VERSION);
            return Ok(());
        }
        [cmd] if cmd == "--print-data-path" => {
            println!("{}", nuo_host::paths::get().data_dir.display());
            return Ok(());
        }
        [cmd] if cmd == "--print-discovery-path" => {
            println!("{}", serve_discovery::global_discovery_path().display());
            return Ok(());
        }
        [cmd, kind] if cmd == "--print-systemd-unit" => {
            print!("{}", service::render_systemd_unit(kind)?);
            return Ok(());
        }
        _ => {}
    }
    let cli = match parse_args(&args) {
        Ok(parsed) => parsed,
        Err(error) => {
            eprintln!("nuo-server: {error}\n\nRun 'nuo-server --help' for usage.");
            std::process::exit(2);
        }
    };

    if cli.show_help {
        print!("{}", help_text());
        return Ok(());
    }
    if cli.show_version {
        println!("nuo-server {}", env!("NUO_BUILD_VERSION"));
        return Ok(());
    }

    #[cfg(target_os = "linux")]
    let supervisor = activation::capture(&cli)?;
    #[cfg(not(target_os = "linux"))]
    let supervisor = host::Supervisor::default();
    provider_registry::init();
    let _tracing_guard = init_tracing();

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .thread_stack_size(WORKER_STACK_BYTES)
        .enable_all()
        .build()?;

    let exit_code = runtime.block_on(run_server(cli, supervisor))?;
    runtime.shutdown_background();
    if exit_code != 0 {
        std::process::exit(exit_code);
    }
    Ok(())
}

async fn run_server(
    cli: ServerCli,
    supervisor: host::Supervisor,
) -> Result<i32, Box<dyn std::error::Error>> {
    let mut lifecycle = host::LifecycleOptions::from_config();
    // Standalone `nuo-server` stays alive indefinitely by default unless the
    // operator explicitly opts into `--idle-exit <minutes>`.
    lifecycle.idle_exit = match cli.idle_exit_minutes.unwrap_or(0) {
        0 => None,
        m => Some(Duration::from_secs(m * 60)),
    };
    if let Some(secs) = cli.shutdown_grace_secs {
        lifecycle.shutdown_grace = Duration::from_secs(secs.max(1));
    }

    #[cfg(unix)]
    let local_endpoint = match &supervisor.listeners.local {
        Some(socket) => Some(nuo_host::ipc::LocalEndpoint::UnixSocket(
            socket
                .local_addr()?
                .as_pathname()
                .ok_or("invalid local socket")?
                .to_owned(),
        )),
        None if supervisor.listeners.tcp.is_some() => None,
        None => Some(serve_discovery::default_local_endpoint().map_err(std::io::Error::other)?),
    };
    #[cfg(not(unix))]
    let local_endpoint =
        Some(serve_discovery::default_local_endpoint().map_err(std::io::Error::other)?);
    let mut disable_tcp = cli.zero_tcp;
    #[cfg(unix)]
    {
        disable_tcp |= supervisor.listeners.local.is_some() && supervisor.listeners.tcp.is_none();
    }
    let port = cli
        .port
        .unwrap_or_else(nuo_server::composition::startup::env_default_port);
    let preset = AgentRoleProfile::developer();
    let outcome = host::run_supervised(
        host::HostIdentity {
            identity: preset.identity.clone(),
            preset,
        },
        host::HostOptions {
            port,
            expose: if cli.public {
                serve::ServeExpose::Public
            } else {
                serve::ServeExpose::Local
            },
            token: None,
            local_auth: !cli.no_local_auth
                && nuo_persistence::config::Config::load().server.local_auth,
            port_fallback: cli.port.is_none(),
            local_endpoint,
            disable_tcp,
        },
        Arc::new(nuo_server::daemon::shutdown::ShutdownGate::new()),
        lifecycle,
        supervisor,
    )
    .await;

    match &outcome {
        host::RunOutcome::Stopped { reason } => {
            eprintln!("nuo-server: stopped ({reason}).");
        }
        host::RunOutcome::ForcedExit { reason } => {
            eprintln!("nuo-server: forced exit ({reason}); grace budget expired.");
        }
        host::RunOutcome::StartupFailed(what) => {
            eprintln!("nuo-server: {what}");
        }
    }
    Ok(outcome.exit_code())
}
