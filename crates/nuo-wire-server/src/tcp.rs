//! TCP binding and connection classification.
use std::net::SocketAddr;
use tokio::net::TcpListener;

/// Backoff ceiling for persistent accept errors (EMFILE and friends): each
/// consecutive failure doubles the wait, capped here, so a resource-exhausted
/// listener degrades to a slow poll instead of a hot spin. Any successful
/// accept resets it.
pub const ACCEPT_BACKOFF_CAP: std::time::Duration = std::time::Duration::from_secs(1);

/// What the first bytes of an accepted TCP connection ask for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TcpTransport {
    /// `Upgrade: websocket` — the control plane.
    WebSocket,
    /// Plain HTTP — the generic health endpoint.
    Http,
}

/// Cap on header bytes examined when splitting HTTP from WebSocket on the
/// single port. A handshake that does not terminate its headers within this
/// budget is rejected.
pub const PEEK_CAP: usize = 16 * 1024;

/// Split an accepted TCP connection into the WebSocket control plane or the
/// plain-HTTP health endpoint. Peek-only: the socket buffer is not consumed,
/// so downstream handshake parsers receive the bytes untouched.
pub async fn classify(stream: &tokio::net::TcpStream) -> std::io::Result<TcpTransport> {
    let mut buf = vec![0u8; PEEK_CAP];
    let mut delay = 1;
    loop {
        let n = stream.peek(&mut buf).await?;
        if n == 0 {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        if let Some(end) = buf[..n].windows(4).position(|w| w == b"\r\n\r\n") {
            return Ok(classify_head(&buf[..end]));
        }
        if n == PEEK_CAP {
            return Err(std::io::ErrorKind::InvalidData.into());
        }
        // Peek leaves partial headers readable. Back off until the next
        // fragment arrives or the caller's handshake deadline expires.
        tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
        delay = (delay * 2).min(50);
    }
}

pub fn classify_head(head: &[u8]) -> TcpTransport {
    let text = String::from_utf8_lossy(head);
    let mut lines = text.lines();
    let request_line = lines.next().unwrap_or("");
    let looks_http = request_line.ends_with("HTTP/1.1") || request_line.ends_with("HTTP/1.0");
    let ws_upgrade = lines.any(|line| {
        let line = line.trim_start();
        line.split_once(':').is_some_and(|(name, value)| {
            name.eq_ignore_ascii_case("upgrade") && value.trim().eq_ignore_ascii_case("websocket")
        })
    });
    if looks_http && !ws_upgrade {
        TcpTransport::Http
    } else {
        TcpTransport::WebSocket
    }
}

/// Bind the TCP listener, falling back to an OS-assigned port when the
/// requested one is taken and `port_fallback` is on (the discovery record
/// then carries the real one). Returns the listener and the port it bound.
pub async fn bind_tcp(
    addr: SocketAddr,
    port_fallback: bool,
) -> std::io::Result<(TcpListener, u16)> {
    match TcpListener::bind(addr).await {
        Ok(l) => {
            let port = l.local_addr()?.port();
            Ok((l, port))
        }
        Err(e) if port_fallback && addr.port() != 0 => {
            let fallback_addr = SocketAddr::new(addr.ip(), 0);
            tracing::warn!(
                %addr,
                error = %e,
                "requested port taken; binding ephemeral port on loopback"
            );
            let l = TcpListener::bind(fallback_addr).await?;
            let port = l.local_addr()?.port();
            Ok((l, port))
        }
        Err(e) => Err(e),
    }
}
