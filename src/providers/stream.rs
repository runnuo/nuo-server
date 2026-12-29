//! A single, bounded, anonymous connection to a pre-authorized plugin URL.
//! No redirects, retry, credentials or peer-controlled diagnostics.
use futures::{SinkExt, StreamExt};
use serde::{Serialize, de::DeserializeOwned};
use tokio::net::TcpStream;
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream, connect_async_with_config,
    tungstenite::{Message, protocol::WebSocketConfig},
};

pub(crate) type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;
pub(crate) const UNAVAILABLE: &str = "provider_unavailable";
const PROTOCOL: &str = "protocol";

pub(crate) async fn connect(url: &str, limit: usize) -> Result<Socket, &'static str> {
    let config = WebSocketConfig::default()
        .read_buffer_size(limit)
        .write_buffer_size(0)
        .max_write_buffer_size(limit * 2)
        .max_message_size(Some(limit))
        .max_frame_size(Some(limit));
    connect_async_with_config(url, Some(config), true)
        .await
        .map(|(socket, _)| socket)
        .map_err(|_| UNAVAILABLE)
}

pub(crate) async fn send(
    socket: &mut Socket,
    request: &impl Serialize,
) -> Result<(), &'static str> {
    let json = serde_json::to_string(request).map_err(|_| PROTOCOL)?;
    socket
        .send(Message::Text(json.into()))
        .await
        .map_err(|_| UNAVAILABLE)
}

/// Return control on ping/pong so callers can still enforce deadlines.
pub(crate) async fn next<T: DeserializeOwned>(
    socket: &mut Socket,
) -> Result<Option<T>, &'static str> {
    match socket.next().await {
        Some(Ok(Message::Text(text))) if text.trim_start().starts_with('{') => {
            serde_json::from_str(&text).map(Some).map_err(|_| PROTOCOL)
        }
        Some(Ok(Message::Ping(_) | Message::Pong(_))) => Ok(None),
        Some(Ok(Message::Close(_))) | None | Some(Err(_)) => Err(UNAVAILABLE),
        _ => Err(PROTOCOL),
    }
}
