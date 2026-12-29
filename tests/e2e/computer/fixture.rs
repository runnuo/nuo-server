//! A controlled form and an independently driven provider. All application
//! traffic crosses the running daemon's real owner IPC and loopback sockets.
use crate::support::{
    ChildGuard, Result,
    streaming::{Peer, ProviderFixture, WAIT},
};
use futures::{SinkExt, StreamExt};
use nuo_protocol::{
    computer::{Action, Event, Request, Surface},
    knowledge::artifact::validate_id,
    wire::{Wire, WireFrame},
};
use nuo_wire_server::wire_channel::{BoxWireSink, BoxWireStream};
use serde_json::json;
use tokio::time::timeout;

const PROVIDER: &str = "studio-computer";

pub(super) fn surface() -> Surface {
    serde_json::from_value(json!({
        "id":"dispatch",
        "controls":[
            {"id":"team","row":0,"label":"Team","state":{"kind":"text","value":"Orchid"}},
            {"id":"priority","row":3,"label":"Urgent","state":{"kind":"checkbox","value":false}},
            {"id":"stock","row":4,"label":"Remaining","state":{"kind":"text","value":"5"}},
            {"id":"private","row":7,"label":"Owner notes","state":{"kind":"text","value":"secret-716"}}
        ]
    })).unwrap()
}

fn open(consent: bool) -> Request {
    Request::Open {
        provider: PROVIDER.into(),
        consent,
        surface: surface(),
        observe: vec!["team".into(), "priority".into(), "stock".into()],
        operate: vec!["team".into(), "priority".into()],
    }
}

pub(super) struct Studio(ProviderFixture);

impl Studio {
    pub async fn install() -> Result<(Self, ChildGuard)> {
        let (host, child) =
            ProviderFixture::install("NUO_TEST_COMPUTER_USE_EXT", PROVIDER, "computer.toml")
                .await?;
        Ok((Self(host), child))
    }

    pub fn revoke(&self) -> Result<()> {
        self.0.revoke()
    }

    pub async fn remote_denied(&self) -> Result<()> {
        let frame = Wire::Computer {
            request: open(true),
        };
        self.0.remote_denied(frame, "ComputerEvent").await
    }

    pub async fn shared_ipc_denied(&self) -> Result<()> {
        let (sink, stream) = self.0.used_connection().await?;
        let mut owner = Owner { sink, stream };
        owner.send(open(true)).await?;
        owner.rejected().await
    }

    pub async fn no_contact(&self) {
        self.0.assert_no_contact().await;
    }

    pub async fn client(&self, consent: bool) -> Result<Owner> {
        let (sink, stream) = self.0.hello().await?;
        let mut owner = Owner { sink, stream };
        owner.send(open(consent)).await?;
        Ok(owner)
    }

    pub async fn session(&self) -> Result<(Owner, Peer, String)> {
        let owner = self.client(true).await?;
        let mut peer = self.0.accept("/v1/computer").await?;
        let observation = peer.observe(&surface()).await?;
        Ok((owner, peer, observation))
    }
}

pub(super) struct Owner {
    sink: BoxWireSink,
    stream: BoxWireStream,
}

impl Owner {
    pub async fn send(&mut self, request: Request) -> Result<()> {
        timeout(WAIT, self.sink.send(Wire::Computer { request })).await??;
        Ok(())
    }

    pub async fn next(&mut self) -> Result<Event> {
        match timeout(WAIT, self.stream.next())
            .await?
            .ok_or("missing computer event")??
        {
            WireFrame::Wire(Wire::ComputerEvent { event }) => Ok(event),
            frame => Err(format!("unexpected IPC frame: {frame:?}").into()),
        }
    }

    pub async fn review(
        &mut self,
        peer: &mut Peer,
        observation: &str,
        operation: Action,
    ) -> Result<String> {
        peer.propose(observation, &operation).await?;
        let Event::Review {
            ticket,
            operation: actual,
            ttl_ms,
        } = self.next().await?
        else {
            return Err("expected approval request before applying control changes".into());
        };
        assert_eq!(actual, operation);
        assert_ne!(ticket, observation);
        validate_id(&ticket)?;
        assert!(ttl_ms > 0);
        Ok(ticket)
    }

    pub async fn ended(mut self, surface: Surface) -> Result<()> {
        assert_eq!(self.next().await?, Event::Ended { surface });
        self.closed().await
    }

    pub async fn rejected(mut self) -> Result<()> {
        let event = self.next().await?;
        assert!(
            matches!(event, Event::Error { .. }),
            "expected refusal, got {event:?}"
        );
        self.closed().await
    }

    async fn closed(mut self) -> Result<()> {
        assert!(
            timeout(WAIT, self.stream.next()).await?.is_none(),
            "unexpected data after terminal event"
        );
        Ok(())
    }
}

impl Peer {
    pub(super) async fn observe(&mut self, expected: &Surface) -> Result<String> {
        let body = self.next().await?;
        let observation = body["observation"]
            .as_str()
            .ok_or("missing observation ID")?;
        validate_id(observation)?;
        // Compare the whole frame. Neither the fourth control (including its
        // label and value) nor an owner's approval ticket belongs upstream.
        assert_eq!(
            body,
            json!({
                "action":"observe","model":"form-1","observation":observation,
                "surface":{"id":"dispatch","controls":expected.controls[..3]},
                "operate":["team","priority"]
            })
        );
        Ok(observation.into())
    }

    pub(super) async fn propose(&mut self, observation: &str, operation: &Action) -> Result<()> {
        self.send(json!({"event":"propose","observation":observation,"operation":operation}))
            .await
    }
}
