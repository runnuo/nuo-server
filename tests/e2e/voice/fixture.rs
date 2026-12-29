//! Drive the two ends of a real daemon separately. Holding either end silent
//! lets each test control the exact set of frames awaiting acknowledgement.
use crate::support::{
    ChildGuard, Result,
    streaming::{Peer, ProviderFixture, WAIT},
};
use futures::{SinkExt, StreamExt};
use nuo_protocol::{
    voice::{Event, Format, Request},
    wire::{Wire, WireFrame},
};
use nuo_wire_server::wire_channel::{BoxWireSink, BoxWireStream};
use serde_json::json;
use std::time::Duration;
use tokio::{net::TcpListener, time::timeout};
use tokio_tungstenite::{
    accept_hdr_async,
    tungstenite::{Error, handshake::server},
};

const PROVIDER: &str = "studio-voice";

pub(super) struct Studio(ProviderFixture);

fn open(consent: bool, formats: Vec<Format>) -> Request {
    Request::Open {
        provider: PROVIDER.into(),
        consent,
        formats,
    }
}

impl Studio {
    pub async fn install() -> Result<(Self, ChildGuard)> {
        let (host, child) =
            ProviderFixture::install("NUO_TEST_VOICE_EXT", PROVIDER, "voice.toml").await?;
        Ok((Self(host), child))
    }

    pub fn endpoint(&self) -> Result<String> {
        self.0.endpoint()
    }

    pub fn grant(&self, endpoint: &str) -> Result<()> {
        self.0.grant(endpoint)
    }

    pub fn revoke(&self) -> Result<()> {
        self.0.revoke()
    }

    pub async fn assert_no_contact(&self) {
        self.0.assert_no_contact().await;
    }

    pub async fn remote_denied(&self) -> Result<()> {
        let frame = Wire::Voice {
            request: open(true, vec![Format::Pcm16Khz]),
        };
        self.0.remote_denied(frame, "VoiceEvent").await
    }

    pub async fn expect_denial(&self, consent: bool, code: &str) -> Result<()> {
        self.client(consent, vec![Format::Pcm16Khz])
            .await?
            .rejected(code)
            .await
    }

    #[allow(clippy::result_large_err)] // tungstenite's handshake callback signature
    pub async fn reject_redirect(&self) -> Result<()> {
        let other = TcpListener::bind("127.0.0.1:0").await?;
        let client = self.client(true, vec![Format::Pcm16Khz]).await?;
        let (socket, _) = timeout(WAIT, self.0.listener.accept()).await??;
        let redirect = http::Response::builder()
            .status(307)
            .header("location", format!("ws://{}/v1/voice", other.local_addr()?))
            .body(None)?;
        let handshake = accept_hdr_async(socket, |_: &server::Request, _| Err(redirect));
        assert!(matches!(
            timeout(WAIT, handshake).await?,
            Err(Error::Http(response)) if response.status() == 307
        ));
        client.rejected("provider_unavailable").await?;
        assert!(
            timeout(Duration::from_millis(100), other.accept())
                .await
                .is_err()
        );
        Ok(())
    }

    pub async fn shared_ipc_denied(&self) -> Result<()> {
        let (sink, stream) = self.0.used_connection().await?;
        let mut client = Client { sink, stream };
        client.send(open(true, vec![Format::Pcm16Khz])).await?;
        client.rejected("dedicated_ipc_required").await
    }

    async fn hello(&self) -> Result<Client> {
        let (sink, stream) = self.0.hello().await?;
        Ok(Client { sink, stream })
    }

    async fn client(&self, consent: bool, formats: Vec<Format>) -> Result<Client> {
        let mut client = self.hello().await?;
        client.send(open(consent, formats)).await?;
        Ok(client)
    }

    pub async fn negotiate(&self, formats: Vec<Format>) -> Result<(Client, Peer)> {
        let client = self.client(true, formats.clone()).await?;
        let mut peer = self.0.accept("/v1/voice").await?;
        assert_eq!(
            peer.next().await?,
            json!({
                "action": "open", "model": "echo-1", "formats": formats
            })
        );
        Ok((client, peer))
    }

    pub async fn ready(&self) -> Result<(Client, Peer)> {
        let (mut client, mut peer) = self.negotiate(vec![Format::Pcm16Khz]).await?;
        peer.send(json!({"event":"ready", "format":"pcm16_16000"}))
            .await?;
        assert_eq!(
            client.next().await?,
            Event::Ready {
                format: Format::Pcm16Khz
            }
        );
        Ok((client, peer))
    }
}

pub(super) struct Client {
    sink: BoxWireSink,
    stream: BoxWireStream,
}

impl Client {
    pub async fn send(&mut self, request: Request) -> Result<()> {
        timeout(WAIT, self.sink.send(Wire::Voice { request })).await??;
        Ok(())
    }

    pub async fn next(&mut self) -> Result<Event> {
        match timeout(WAIT, self.stream.next())
            .await?
            .ok_or("missing voice event")??
        {
            WireFrame::Wire(Wire::VoiceEvent { event }) => Ok(event),
            frame => Err(format!("unexpected IPC frame: {frame:?}").into()),
        }
    }

    pub async fn capture(&mut self, peer: &mut Peer, seq: u64, pcm: &str) -> Result<()> {
        self.send(Request::Audio {
            seq,
            pcm: pcm.into(),
        })
        .await?;
        assert_eq!(
            peer.next().await?,
            json!({"action":"audio","seq":seq,"pcm":pcm})
        );
        Ok(())
    }

    pub async fn terminal(mut self, expected: Event) -> Result<()> {
        assert_eq!(self.next().await?, expected);
        assert!(
            timeout(WAIT, self.stream.next()).await?.is_none(),
            "voice IPC stayed open or delivered late data"
        );
        Ok(())
    }

    pub async fn rejected(self, code: &str) -> Result<()> {
        self.terminal(Event::Error { code: code.into() }).await
    }
}

impl Peer {
    pub(super) async fn playback(
        &mut self,
        client: &mut Client,
        seq: u64,
        pcm: &str,
    ) -> Result<()> {
        self.send(json!({"event":"audio","seq":seq,"pcm":pcm}))
            .await?;
        assert_eq!(
            client.next().await?,
            Event::Audio {
                seq,
                pcm: pcm.into()
            }
        );
        Ok(())
    }
}
