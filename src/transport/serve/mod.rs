//! The server WebSocket / local IPC control plane.
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU16, Ordering};
use tokio_util::sync::CancellationToken;

use crate::daemon::shutdown::ShutdownGate;

pub mod connection;
mod notice;
pub mod options;
use nuo_wire_server::{auth, conn_table, tcp};

#[cfg(test)]
mod tests;

pub use auth::{
    check_bearer, check_credentials, constant_time_eq, generate_token, host_part, is_loopback_host,
    reject_forbidden, reject_unauthorized, validate_origin,
};
pub use conn_table::ConnTable;
use connection::{ServeCtx, spawn_local_connection, spawn_tcp_connection};
pub use nuo_protocol::wire::{ControlRequest, ThreadTarget, Wire, WireFrame};
pub use options::{
    ServeExpose, ServeHandle, ServeOptions, Startup, StartupParts, protocol_mismatch_error,
    server_version,
};

pub use tcp::{ACCEPT_BACKOFF_CAP, bind_tcp};

/// Read-only view scoped to one running instance. No registry, listener
/// handles or credentials are retained by an endpoint query.
pub(crate) struct ListenerEndpoints {
    port: AtomicU16,
    local_endpoint: Option<nuo_host::ipc::LocalEndpoint>,
}

impl ListenerEndpoints {
    fn report(&self, owner_ipc: bool) -> nuo_protocol::ServerEndpointsReport {
        let port = self.port.load(Ordering::Acquire);
        nuo_protocol::ServerEndpointsReport {
            tcp_port: port,
            tcp_active: port != 0,
            local_endpoint: self
                .local_endpoint
                .as_ref()
                .filter(|_| owner_ipc)
                .map(ToString::to_string),
        }
    }
}

pub fn start_server(
    opts: ServeOptions,
    registry: Arc<crate::hosting::registry::ThreadRegistry>,
) -> ServeHandle {
    start_with_listeners(opts, registry, Listeners::default())
}

#[derive(Default)]
pub struct Listeners {
    pub tcp: Option<std::net::TcpListener>,
    #[cfg(unix)]
    pub local: Option<std::os::unix::net::UnixListener>,
}

pub(crate) fn start_with_listeners(
    opts: ServeOptions,
    registry: Arc<crate::hosting::registry::ThreadRegistry>,
    listeners: Listeners,
) -> ServeHandle {
    let (actual_port_tx, actual_port_rx) =
        tokio::sync::oneshot::channel::<Result<u16, std::io::Error>>();
    let cancel = CancellationToken::new();
    let conns = Arc::new(ConnTable::new());
    let tasks = Arc::new(crate::daemon::shutdown::TaskBook::new());
    // Use the caller's ShutdownGate when provided (`crate::daemon::host::run_inner`) so
    // signals and idle exit share one gate with
    // zero forwarding tasks. Standalone tests fall back to a fresh gate.
    let gate = opts
        .gate
        .clone()
        .unwrap_or_else(|| Arc::new(ShutdownGate::new().with_version(server_version())));
    let token = opts.token.clone().or_else(|| match opts.expose {
        ServeExpose::Public => Some(generate_token()),
        // Loopback auth: generated per start, published owner-only
        // in the discovery record; Rust clients read and present it, browser
        // clients use the `bearer.` subprotocol.
        ServeExpose::Local if opts.local_auth => Some(generate_token()),
        ServeExpose::Local => None,
    });
    let bind_addr: SocketAddr = match opts.expose {
        ServeExpose::Local => ([127, 0, 0, 1], opts.port).into(),
        ServeExpose::Public => ([0, 0, 0, 0], opts.port).into(),
    };
    let port_fallback = opts.port_fallback;
    let expose = opts.expose;
    let endpoints = Arc::new(ListenerEndpoints {
        port: AtomicU16::new(0),
        local_endpoint: opts.local_endpoint.clone(),
    });

    if opts.disable_tcp {
        // [INV-SERVER-03] Zero TCP on Client-Bound Posture:
        // Pure UDS/Local IPC mode — no TCP socket listener spawned.
        let _ = actual_port_tx.send(Ok(0));
    } else {
        let cc = cancel.clone();
        let tf = token.clone();
        let registry = registry.clone();
        let conns = conns.clone();
        let tasks = tasks.clone();
        let gate = gate.clone();
        let endpoints = endpoints.clone();
        let handle = tokio::spawn(async move {
            let bound = if let Some(socket) = listeners.tcp {
                socket.set_nonblocking(true).and_then(|()| {
                    let port = socket.local_addr()?.port();
                    Ok((tokio::net::TcpListener::from_std(socket)?, port))
                })
            } else {
                bind_tcp(bind_addr, port_fallback).await
            };
            let listener = match bound {
                Ok((l, actual)) => {
                    endpoints.port.store(actual, Ordering::Release);
                    let _ = actual_port_tx.send(Ok(actual));
                    tracing::info!(%bind_addr,actual_port=actual,auth=tf.is_some(),"nuo server: listener started");
                    l
                }
                Err(e) => {
                    // Surface the real io::Error: the run loop turns it into
                    // a fatal shutdown (readable at the top level), not a
                    // bare RecvError.
                    let _ = actual_port_tx.send(Err(std::io::Error::new(
                        e.kind(),
                        format!("could not bind {bind_addr}: {e}"),
                    )));
                    return;
                }
            };
            // Exponential backoff across *consecutive* accept failures so a
            // resource-exhausted listener (EMFILE) degrades to a slow poll
            // instead of a hot spin; any success resets it.
            let mut backoff = std::time::Duration::from_millis(5);
            loop {
                tokio::select! {_=cc.cancelled()=>{tracing::info!("nuo server: cancelled");break;}
                ac=listener.accept()=>{let(stream,peer)=match ac{Ok(c)=>c,Err(e)=>{tracing::warn!(error=%e,backoff_ms=backoff.as_millis() as u64,"nuo server: accept failed");tokio::time::sleep(backoff).await;backoff=(backoff*2).min(ACCEPT_BACKOFF_CAP);continue;}};
                backoff=std::time::Duration::from_millis(5);
                spawn_tcp_connection(
                    stream,
                    ServeCtx {
                        registry: registry.clone(),
                        conns: conns.clone(),
                        gate: gate.clone(),
                        endpoints: endpoints.clone(),
                    },
                    tf.clone(),
                    expose,
                    peer.to_string(),
                );}}
            }
            endpoints.port.store(0, Ordering::Release);
        });
        tasks.track("tcp-accept", handle);
    }

    let local_rx = {
        let (local_tx, local_rx) = tokio::sync::oneshot::channel::<
            Result<Option<nuo_host::ipc::LocalEndpoint>, std::io::Error>,
        >();
        if let Some(endpoint) = opts.local_endpoint.clone() {
            let cc = cancel.clone();
            let registry = registry.clone();
            let conns = conns.clone();
            let tasks = tasks.clone();
            let gate = gate.clone();
            let handle = tokio::spawn(async move {
                #[cfg(unix)]
                let bound = match listeners.local {
                    Some(socket) => nuo_host::ipc::LocalListener::inherited(socket),
                    None => nuo_host::ipc::LocalListener::bind(&endpoint),
                };
                #[cfg(not(unix))]
                let bound = nuo_host::ipc::LocalListener::bind(&endpoint);
                let mut listener = match bound {
                    Ok(l) => {
                        let _ = local_tx.send(Ok(Some(endpoint.clone())));
                        l
                    }
                    Err(e) => {
                        tracing::error!(endpoint=?endpoint,error=%e,"nuo server: local IPC bind failed");
                        let _ = local_tx.send(Err(e));
                        return;
                    }
                };
                tracing::info!(endpoint=?endpoint,"nuo server: local IPC listener started");
                let mut backoff = std::time::Duration::from_millis(5);
                loop {
                    tokio::select! {
                        _ = cc.cancelled() => {
                            tracing::info!("nuo server: local IPC cancelled");
                            break;
                        }
                        ac = listener.accept() => {
                            let stream = match ac {
                                Ok(c) => c,
                                Err(e) => {
                                    tracing::warn!(
                                        error = %e,
                                        backoff_ms = backoff.as_millis() as u64,
                                        "nuo server: local IPC accept failed"
                                    );
                                    tokio::time::sleep(backoff).await;
                                    backoff = (backoff * 2).min(ACCEPT_BACKOFF_CAP);
                                    continue;
                                }
                            };
                            backoff = std::time::Duration::from_millis(5);
                            spawn_local_connection(
                                stream,
                                ServeCtx {
                                    registry: registry.clone(),
                                    conns: conns.clone(),
                                    gate: gate.clone(),
                                    endpoints: endpoints.clone(),
                                },
                                format!("local:{endpoint:?}"),
                            );
                        }
                    }
                }
            });
            tasks.track("local-ipc-accept", handle);
        } else {
            let _ = local_tx.send(Ok(None));
        }
        local_rx
    };

    ServeHandle {
        startup: Startup {
            port: Some(actual_port_rx),
            local_ready: Some(local_rx),
        },
        cancel,
        conns,
        tasks,
        token,
        gate,
        version: server_version(),
    }
}
