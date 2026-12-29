use nuo_protocol::{ControlRequest, PluginKind};
pub fn run(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    let json = args.iter().any(|s| s == "--json");
    let force = args.iter().any(|s| s == "--force");
    let isolated = args.iter().filter(|s| *s == "--isolated").count();
    let words = args
        .iter()
        .map(String::as_str)
        .filter(|s| !matches!(*s, "--json" | "--force" | "--isolated"))
        .collect::<Vec<_>>();
    if isolated > 1 || (isolated == 1 && !matches!(words.as_slice(), ["install", _])) {
        return Err("--isolated is only valid once for plugin install DIR".into());
    }
    // Keep the private snapshot alive until the daemon finishes installation.
    let _snapshot;
    let parse = |k: &str| PluginKind::parse(k).ok_or("expected provider, agent or tool");
    let request = match words.as_slice() {
        ["activate", digest, group, id] if !force => ControlRequest::ActivateExtensionMember {
            digest: (*digest).into(),
            group: (*group).into(),
            id: (*id).into(),
        },
        ["install", source] => {
            let path = std::path::Path::new(source);
            if path.is_symlink() {
                return Err("refusing a symlinked plugin directory".into());
            }
            let path = if isolated == 1 {
                let (stage, checked) = nuo_plugin_host::lifecycle::stage_isolated(path)?;
                _snapshot = stage;
                checked
            } else {
                path.to_path_buf()
            };
            ControlRequest::InstallPlugin {
                source: path
                    .canonicalize()?
                    .to_str()
                    .ok_or("expected UTF-8 path")?
                    .into(),
                force,
            }
        }
        ["uninstall", "revision", digest] if !force => ControlRequest::RemovePluginRevision {
            digest: digest.to_string(),
        },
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
                "nuo-server plugin list | doctor [--json] | install DIR [--isolated] [--force] | activate DIGEST GROUP ID | uninstall KIND ID [--force] | reload KIND | approve KIND ID | revoke KIND ID [--json]"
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
    let display_name = |item: &serde_json::Value| {
        let name = item["name"]
            .as_str()
            .unwrap_or_default()
            .replace(char::is_control, " ");
        if let Ok(o) = serde_json::from_value::<nuo_protocol::extension_contract::MemberOrigin>(
            item["origin"].clone(),
        ) && o.valid()
        {
            format!(
                "{name} · {}/{}@{}",
                o.extension,
                o.member,
                &o.revision[..12]
            )
        } else {
            name
        }
    };
    let payload = owner_control(request).await?;
    let data: serde_json::Value = serde_json::from_str(&payload)?;
    if !json && let Some(summary) = data["summary"].as_str() {
        println!("{summary}");
    } else if !json && let Some(entries) = data["entries"].as_array() {
        for extension in data["extensions"].as_array().into_iter().flatten() {
            let labels = extension["provides"]
                .as_object()
                .into_iter()
                .flat_map(|map| map.keys().map(String::as_str))
                .collect::<Vec<_>>()
                .join(",");
            println!(
                "{}\t{}\t{}\t{}",
                labels,
                extension["metadata"]["id"].as_str().unwrap_or("?"),
                extension["digest"].as_str().unwrap_or("?"),
                display_name(&extension["metadata"])
            );
        }
        for revision in data["bundles"].as_array().into_iter().flatten() {
            println!(
                "bundle\t{}\t{}\t{}",
                revision["manifest"]["id"].as_str().unwrap_or("?"),
                revision["digest"].as_str().unwrap_or("?"),
                display_name(&revision["manifest"])
            );
        }
        for e in entries {
            println!(
                "{}\t{}\t{}\t{}",
                e["kind"]
                    .as_str()
                    .and_then(PluginKind::parse)
                    .map(PluginKind::as_str)
                    .unwrap_or("?"),
                e["id"].as_str().unwrap_or("?"),
                e["admission"].as_str().unwrap_or("?"),
                display_name(e)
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
