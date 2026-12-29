//! Loopback provider plugins exercised through an isolated owner IPC session.
use crate::{
    knowledge::Fixture,
    support::{
        ChildGuard, Cli, Result,
        ws::{connect_ws, next_json},
    },
};
use futures::{SinkExt, StreamExt};
use nuo_protocol::{
    ControlRequest, PROTOCOL_VERSION,
    wire::{Wire, WireFrame},
};
use nuo_wire_server::{
    serve_discovery::Discovery,
    wire_channel::{BoxWireSink, BoxWireStream, native_framed_split},
};
use serde_json::{Value, json};
use std::{fs, io::Write, path::PathBuf, time::Duration};
use tokio::{
    net::{TcpListener, TcpStream},
    time::timeout,
};
use tokio_tungstenite::{
    WebSocketStream, accept_hdr_async,
    tungstenite::{Error, Message, error::ProtocolError, handshake::server},
};

pub(crate) const WAIT: Duration = Duration::from_secs(5);

pub(crate) struct ProviderFixture {
    f: Fixture,
    pub listener: TcpListener,
    provider: &'static str,
    policy: PathBuf,
}

impl ProviderFixture {
    pub async fn install(
        var: &str,
        provider: &'static str,
        policy_file: &str,
    ) -> Result<(Self, ChildGuard)> {
        let f = Fixture::empty()?;
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let path = PathBuf::from(std::env::var(var)?);
        let manifest = fs::read_to_string(path.join("provider.toml"))?;
        let root = "https://studio.example/v1";
        assert_eq!(manifest.matches(root).count(), 1);
        let package = f.sandbox.workspace().join(provider);
        let policy = f.sandbox.config_dir().join(policy_file);
        let studio = Self {
            f,
            listener,
            provider,
            policy,
        };
        studio.f.sandbox.write_file(
            &package.join("provider.toml"),
            manifest.replace(root, &studio.endpoint()?),
        )?;
        studio.grant(&studio.endpoint()?)?;
        let child = studio.f.start()?;
        Cli::new(&crate::server_binary(), &studio.f.sandbox)
            .args(["plugin", "install", provider])
            .success()?;
        Ok((studio, child))
    }

    pub fn endpoint(&self) -> Result<String> {
        Ok(format!("http://{}/v1", self.listener.local_addr()?))
    }

    pub fn grant(&self, endpoint: &str) -> Result<()> {
        let mut policy = nuo_host::secure_file::create_private_file(&self.policy)?;
        writeln!(
            policy,
            "[[grants]]\nprovider='{}'\nendpoint='{endpoint}'",
            self.provider
        )?;
        Ok(())
    }

    pub fn revoke(&self) -> Result<()> {
        fs::remove_file(&self.policy)?;
        Ok(())
    }

    pub async fn assert_no_contact(&self) {
        assert_eq!(self.f.mock.request_count(), 0);
        assert!(
            timeout(Duration::from_millis(100), self.listener.accept())
                .await
                .is_err()
        );
    }

    pub async fn remote_denied(&self, frame: Wire, event: &str) -> Result<()> {
        let mut ws = connect_ws(&self.f.sandbox).await?;
        ws.send(Message::Text(serde_json::to_string(&frame)?.into()))
            .await?;
        assert_eq!(
            next_json(&mut ws).await?,
            json!({"type":event,"event":{"event":"error","code":"owner_ipc_required"}})
        );
        Ok(())
    }

    pub async fn hello(&self) -> Result<(BoxWireSink, BoxWireStream)> {
        let record: Discovery =
            serde_json::from_slice(&fs::read(self.f.sandbox.discovery_path())?)?;
        let ipc = record.local_endpoint.ok_or("missing local IPC endpoint")?;
        let (mut sink, mut stream) = native_framed_split(nuo_host::ipc::connect(&ipc).await?);
        sink.send(Wire::Hello {
            protocol: PROTOCOL_VERSION,
            version: None,
            posture: Default::default(),
            monitor: None,
        })
        .await?;
        assert!(matches!(
            timeout(WAIT, stream.next())
                .await?
                .ok_or("missing hello")??,
            WireFrame::Wire(Wire::ServerHello {
                protocol: PROTOCOL_VERSION,
                ..
            })
        ));
        Ok((sink, stream))
    }

    /// Owner IPC must be dedicated to a single stream. A connection already
    /// used for a control request cannot switch to a privileged session.
    pub async fn used_connection(&self) -> Result<(BoxWireSink, BoxWireStream)> {
        let (mut sink, mut stream) = self.hello().await?;
        sink.send(Wire::Control {
            request_id: 7,
            request: ControlRequest::GetServerEndpoints,
        })
        .await?;
        let reply = timeout(WAIT, stream.next())
            .await?
            .ok_or("missing control reply")??;
        assert!(matches!(
            reply,
            WireFrame::Wire(Wire::ControlReply {
                request_id: 7,
                ok: true,
                ..
            })
        ));
        Ok((sink, stream))
    }

    #[allow(clippy::result_large_err)] // tungstenite's handshake callback signature
    pub async fn accept(&self, path: &str) -> Result<Peer> {
        let (socket, _) = timeout(WAIT, self.listener.accept()).await??;
        let handshake = accept_hdr_async(socket, |request: &server::Request, response| {
            assert_eq!(request.uri().to_string(), path);
            for name in ["authorization", "cookie", "sec-websocket-protocol"] {
                assert!(!request.headers().contains_key(name));
            }
            Ok(response)
        });
        Ok(Peer(timeout(WAIT, handshake).await??))
    }
}

pub(crate) struct Peer(WebSocketStream<TcpStream>);

impl Peer {
    pub async fn next(&mut self) -> Result<Value> {
        let frame = timeout(WAIT, self.0.next())
            .await?
            .ok_or("missing provider request")??;
        let Message::Text(text) = frame else {
            return Err("expected a JSON provider request".into());
        };
        Ok(serde_json::from_str(&text)?)
    }

    pub async fn send(&mut self, event: Value) -> Result<()> {
        timeout(WAIT, self.0.send(Message::Text(event.to_string().into()))).await??;
        Ok(())
    }

    /// Interrupt/cancel notification is best-effort. The provider must never
    /// receive a new observation or audio after termination.
    pub async fn closed(mut self, notice: Option<&str>) -> Result<()> {
        let mut frame = timeout(WAIT, self.0.next()).await?;
        if let (Some(action), Some(Ok(Message::Text(text)))) = (notice, &frame) {
            assert_eq!(
                serde_json::from_str::<Value>(text)?,
                json!({"action": action})
            );
            frame = timeout(WAIT, self.0.next()).await?;
        }
        assert!(
            matches!(
                frame,
                None | Some(Ok(Message::Close(_)))
                    | Some(Err(Error::ConnectionClosed | Error::Io(_)))
                    | Some(Err(Error::Protocol(
                        ProtocolError::ResetWithoutClosingHandshake
                    )))
            ),
            "provider received unexpected data after termination"
        );
        Ok(())
    }
}
