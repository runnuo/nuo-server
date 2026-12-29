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
use commands::plugin;
use std::sync::Arc;
use std::time::Duration;

use nuo_protocol::AgentDefinition;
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
        [cmd, rest @ ..] if cmd == "storage" => {
            let dirs = nuo_host::paths::get();
            match rest {
                [op] if op == "status" => {
                    let status = nuo_persistence::db::journal_status(&dirs)?;
                    println!("{}", serde_json::to_string_pretty(&status)?);
                }
                [op] if op == "compact" => {
                    // Keep machine-readable output on stdout, including when
                    // a damaged session needs a diagnostic on stderr.
                    let _ = tracing_subscriber::fmt()
                        .with_max_level(tracing::Level::WARN)
                        .with_writer(std::io::stderr)
                        .try_init();
                    let report = nuo_persistence::db::compact_journals_offline(&dirs)?;
                    println!("{}", serde_json::to_string_pretty(&report)?);
                    if report.failed_sessions != 0 {
                        return Err("some sessions could not be compacted".into());
                    }
                }
                _ => return Err("usage: nuo-server storage status | compact".into()),
            }
            return Ok(());
        }
        [cmd, op, argument] if cmd == "app" => {
            let result = nuo_plugin_host::app::command(op, argument)?;
            println!("{}", serde_json::to_string_pretty(&result)?);
            return Ok(());
        }
        [cmd, rest @ ..] if cmd == "schedule" => {
            use nuo_server::schedules;
            let result = match rest {
                [op] if op == "list" => schedules::inspect(None),
                [op,id] if op=="snapshot" => schedules::snapshot(id),
                [op, id] if op == "show" => schedules::inspect(Some(id)),
                [op, id] if op == "review" => schedules::review(id, None),
                [op, id, reference] if matches!(op.as_str(), "approve" | "reject" | "revoke") => {
                    schedules::review(id, Some((op, reference)))
                }
                [op, id] if op == "feedback" => schedules::feedback(id, None),
                [op, id, reference, rating] if op == "feedback" => {
                    schedules::feedback(id, Some((reference, rating)))
                }
                [op, id] if op == "agenda" => schedules::agenda(id, None),
                [op, id, reference, action] if op == "agenda" => {
                    schedules::agenda(id, Some((reference, action)))
                }
                [op, id] if op == "strategy" => schedules::strategy(id, None),
                [op, id, reference, action] if op == "strategy" => {
                    schedules::strategy(id, Some((reference, action)))
                }
                [op] if op == "inbox" => schedules::inbox(),
                [op, topic, event] if op == "emit" => schedules::emit(topic, event),
                [op, id, attempt] if op == "ack" => {
                    schedules::acknowledge(id, attempt.parse::<u64>()?)
                }
                [op] if matches!(op.as_str(), "-h" | "--help") => {
                    print!("{}", help_text());
                    return Ok(());
                }
                _ => return Err(concat!(
                    "usage: nuo-server schedule list | show ID | snapshot ID | review ID | approve ID REF | ",
                    "reject ID REF | revoke ID REF | feedback ID [REF useful|irrelevant|disputed|clear] | ",
                    "agenda ID [REF approve|reject|stop|clear] | ",
                    "strategy ID [REF approve|reject|clear|helpful|mistake|unrate] | ",
                    "emit TOPIC EVENT_ID | inbox | ack ID ATTEMPT"
                )
                .into()),
            }?;
            println!("{}", serde_json::to_string_pretty(&result)?);
            return Ok(());
        }
        [cmd, op, dir, rest @ ..] if cmd == "plugin" && op == "tools" && rest.len() <= 1 => {
            println!(
                "{}",
                nuo_plugin_host::lifecycle::tools(dir.as_ref(), rest.first().map(String::as_str))?
            );
            return Ok(());
        }
        [cmd, op, id, from, to, flags @ ..] if cmd == "plugin" && op == "switch" => {
            let apply = match flags {
                [] => false,
                [flag] if flag == "--apply" => true,
                _ => {
                    return Err(
                        "expected plugin switch PLAN FROM_DIGEST TO_DIGEST [--apply]".into(),
                    );
                }
            };
            let receipt = nuo_server::schedules::switch_revision(id, from, to, apply)?;
            println!("{}", serde_json::to_string_pretty(&receipt)?);
            return Ok(());
        }
        [cmd, op, digest, id, session] if cmd == "plugin" && op == "draft" => {
            print!("{}", nuo_plugin_host::app::draft(digest, id, session)?);
            return Ok(());
        }
        [cmd, op, dir, rest @ ..] if cmd == "plugin" && op == "init" => {
            return nuo_plugin_host::author::init(dir.as_ref(), rest);
        }
        [cmd, op, dir, rest @ ..] if cmd == "plugin" && op == "verify" => {
            return nuo_plugin_host::author::verify(dir.as_ref(), rest);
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
        [cmd, op, flags @ ..] if cmd == "plugin" && op == "doctor" => {
            let json = match flags {
                [] => false,
                [flag] if flag == "--json" => true,
                _ => return Err("usage: nuo-server plugin doctor [--json]".into()),
            };
            let report = nuo_plugin_host::lifecycle::doctor::run();
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                println!("{}", report.render_human());
            }
            if !report.ok {
                std::process::exit(1);
            }
            return Ok(());
        }
        [cmd, rest @ ..] if cmd == "plugin" => return plugin::run(rest),
        [cmd, rest @ ..] if matches!(cmd.as_str(), "update" | "upgrade") => {
            return commands::update::run(rest);
        }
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

    #[cfg(unix)]
    if let Some(alias) = &cli.instance_alias {
        let dirs = cli::with_instance_alias(nuo_host::paths::get(), alias)?;
        if !matches!(nuo_host::paths::set_default(dirs), Ok(None)) {
            return Err("server paths already initialized".into());
        }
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
    let preset = AgentDefinition::developer();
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
