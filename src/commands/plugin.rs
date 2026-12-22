use nuo_protocol::{ControlRequest, PluginKind};
pub fn run(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    let json = args.iter().any(|s| s == "--json");
    let force = args.iter().any(|s| s == "--force");
    let words = args
        .iter()
        .map(String::as_str)
        .filter(|s| *s != "--json" && *s != "--force")
        .collect::<Vec<_>>();
    let parse = |k: &str| PluginKind::parse(k).ok_or("expected provider, role or tool");
    let request = match words.as_slice() {
        ["install", source] => {
            let path = std::path::Path::new(source);
            if path.is_symlink() {
                return Err("refusing a symlinked plugin directory".into());
            }
            ControlRequest::InstallPlugin {
                source: path
                    .canonicalize()?
                    .to_str()
                    .ok_or("expected UTF-8 path")?
                    .into(),
                force,
            }
        }
        ["uninstall", kind, id] => ControlRequest::UninstallPlugin {
            kind: parse(kind)?,
            id: id.to_string(),
            force,
        },
        _ if force => return Err("--force is only valid for install or uninstall".into()),
        ["list"] => ControlRequest::QueryPluginInventory,
        ["reload", kind] => ControlRequest::ReloadPlugins { kind: parse(kind)? },
        ["approve", kind, id] => ControlRequest::ApprovePlugin {
            kind: parse(kind)?,
            id: id.to_string(),
        },
        ["revoke", kind, id] => ControlRequest::RevokePlugin {
            kind: parse(kind)?,
            id: id.to_string(),
        },
        ["--help"] | ["-h"] => {
            println!(
                "nuo-server plugin list | install DIR [--force] | uninstall KIND ID [--force] | reload KIND | approve KIND ID | revoke KIND ID [--json]"
            );
            return Ok(());
        }
        _ => return Err("invalid plugin command (see nuo-server plugin --help)".into()),
    };
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(send(request, json))
}

async fn send(request: ControlRequest, json: bool) -> Result<(), Box<dyn std::error::Error>> {
    let payload = owner_control(request).await?;
    let data: serde_json::Value = serde_json::from_str(&payload)?;
    if !json && let Some(summary) = data["summary"].as_str() {
        println!("{summary}");
    } else if !json && let Some(entries) = data["entries"].as_array() {
        for e in entries {
            println!(
                "{}\t{}\t{}",
                e["kind"].as_str().unwrap_or("?"),
                e["id"].as_str().unwrap_or("?"),
                e["admission"].as_str().unwrap_or("?")
            )
        }
    } else {
        println!("{payload}")
    }
    Ok(())
}

/// Administrative traffic never falls back to TCP, including loopback.
async fn owner_control(request: ControlRequest) -> Result<String, Box<dyn std::error::Error>> {
    use futures::{SinkExt, StreamExt};
    use nuo_protocol::{
        MonitorEvent,
        wire::{NativeWireCodec, ServerHelloInfo, Wire, WireFrame},
    };
    use std::time::Duration;
    use tokio::time::timeout;
    let server = tokio::task::spawn_blocking(nuo_host::discovery::read_live_record)
        .await?
        .ok_or(
            "no running local server. Start it with `nuo-server run` or through your service supervisor",
        )?;
    let endpoint = server
        .local_endpoint
        .clone()
        .ok_or("plugin management requires local IPC")?;
    let (mut stream, mut phase) = timeout(Duration::from_secs(10), async {
        let io = nuo_host::ipc::connect(&endpoint).await?;
        let mut stream = tokio_util::codec::Framed::new(io, NativeWireCodec);
        stream
            .send(Wire::hello(
                env!("CARGO_PKG_VERSION"),
                Default::default(),
                None,
            ))
            .await?;
        let frame = stream.next().await.ok_or("server closed before Hello")??;
        let hello = ServerHelloInfo::decode(frame)
            .map_err(|e| format!("plugin handshake failed: {e:?}"))?;
        Ok::<_, Box<dyn std::error::Error>>((stream, hello.phase))
    })
    .await
    .map_err(|_| "timed out connecting to owner IPC")??;
    timeout(Duration::from_secs(300), async {
        while phase.is_initializing() {
            match stream
                .next()
                .await
                .ok_or("server closed during startup")??
            {
                WireFrame::Wire(Wire::Monitor {
                    event: MonitorEvent::ServerPhaseChanged(next),
                }) => phase = next,
                WireFrame::Wire(Wire::Error { message, .. }) => return Err(message.into()),
                WireFrame::Undecodable { detail, .. } => return Err(detail.into()),
                _ => {}
            }
        }
        if !phase.admits_work() {
            return Err(format!("server unavailable: {phase:?}").into());
        }
        Ok::<_, Box<dyn std::error::Error>>(())
    })
    .await
    .map_err(|_| "server startup timed out")??;
    timeout(Duration::from_secs(10), async {
        stream
            .send(Wire::Control {
                request_id: 1,
                request,
            })
            .await?;
        loop {
            match stream
                .next()
                .await
                .ok_or("server closed before control reply")??
            {
                WireFrame::Wire(Wire::ControlReply {
                    request_id: 1,
                    ok: true,
                    payload,
                    ..
                }) => return payload.ok_or_else(|| "missing plugin reply".into()),
                WireFrame::Wire(Wire::ControlReply {
                    request_id: 1,
                    error,
                    code,
                    ..
                }) => {
                    return Err(format!(
                        "{}: {}",
                        code.as_deref().unwrap_or("control"),
                        error.as_deref().unwrap_or("request refused")
                    )
                    .into());
                }
                WireFrame::Wire(Wire::Error { message, .. }) => return Err(message.into()),
                WireFrame::Undecodable { detail, .. } => return Err(detail.into()),
                _ => {}
            }
        }
    })
    .await
    .map_err(|_| "plugin reply timed out; check inventory before retrying")?
}
