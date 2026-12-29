use super::Sandbox;
use futures::{SinkExt, StreamExt};
use std::time::Duration;
use tokio_tungstenite::tungstenite::Message as WsMsg;

pub(crate) type WsStream =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

pub(crate) async fn connect_ws(sandbox: &Sandbox) -> crate::support::Result<WsStream> {
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    let bytes = std::fs::read(sandbox.discovery_path())?;
    let record: nuo_wire_server::serve_discovery::Discovery = serde_json::from_slice(&bytes)?;
    let url = format!("ws://127.0.0.1:{}", record.port);
    let mut req = url.into_client_request()?;
    if let Some(token) = record.token.as_deref().filter(|t| !t.is_empty()) {
        req.headers_mut()
            .insert("Sec-WebSocket-Protocol", format!("bearer.{token}").parse()?);
    }
    let (mut ws, _) = tokio_tungstenite::connect_async(req).await?;
    ws.send(WsMsg::Text(
        serde_json::json!({
            "type": "Hello",
            "protocol": nuo_protocol::PROTOCOL_VERSION,
            "version": env!("CARGO_PKG_VERSION"),
            "posture": "Interactive"
        })
        .to_string()
        .into(),
    ))
    .await?;
    let hello = tokio::time::timeout(Duration::from_secs(10), async {
        while let Some(frame) = ws.next().await {
            if let WsMsg::Text(txt) = frame? {
                let v: serde_json::Value = serde_json::from_str(&txt)?;
                if v["type"] == "ServerHello" {
                    return Ok::<_, Box<dyn std::error::Error + Send + Sync>>(v);
                }
            }
        }
        Err("socket closed before ServerHello".into())
    })
    .await??;
    assert_eq!(hello["protocol"], nuo_protocol::PROTOCOL_VERSION);
    Ok(ws)
}

pub(crate) async fn next_json(ws: &mut WsStream) -> crate::support::Result<serde_json::Value> {
    let frame = tokio::time::timeout(Duration::from_secs(20), ws.next())
        .await?
        .ok_or("websocket closed unexpectedly")??;
    match frame {
        WsMsg::Text(txt) => Ok(serde_json::from_str(&txt)?),
        other => Err(format!("unexpected ws frame: {other:?}").into()),
    }
}
