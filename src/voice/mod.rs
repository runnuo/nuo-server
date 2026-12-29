//! A single native IPC connection owns all voice state. Dropping this future
//! on disconnect or daemon shutdown drops the upstream socket and both credits.
//! Samples never enter thread subscriptions, persistence or retry machinery.
mod flow;
mod provider;

use flow::Flow;
use futures::{SinkExt, StreamExt};
use nuo_protocol::{
    voice::{Event, Request},
    wire::{Wire, WireFrame},
};
use nuo_wire_server::wire_channel::{BoxWireSink, BoxWireStream};
use provider::Target;
use tokio::{
    sync::Semaphore,
    time::{Duration, Instant, sleep_until, timeout},
};

type Result<T> = std::result::Result<T, &'static str>;
const PROTOCOL: &str = "protocol";
const DENIED: &str = "denied";
const TIMEOUT: &str = "timeout";
const DISCONNECTED: &str = "disconnected";
const IDLE: Duration = Duration::from_secs(30);
const CHECK_INTERVAL: Duration = Duration::from_millis(250);
const WRITE_TIMEOUT: Duration = Duration::from_secs(1);
static SESSIONS: Semaphore = Semaphore::const_new(8);

pub(crate) async fn reject(sink: &mut BoxWireSink, code: &str) {
    let _ = deliver(sink, Event::Error { code: code.into() }).await;
}

async fn deliver(sink: &mut BoxWireSink, event: Event) -> Result<()> {
    timeout(WRITE_TIMEOUT, sink.send(Wire::VoiceEvent { event }))
        .await
        .map_err(|_| DISCONNECTED)?
        .map_err(|_| DISCONNECTED)
}

async fn receive(source: &mut BoxWireStream) -> Result<Request> {
    match source.next().await {
        Some(Ok(WireFrame::Wire(Wire::Voice { request }))) => Ok(request),
        Some(Ok(_)) => Err(PROTOCOL),
        _ => Err(DISCONNECTED),
    }
}

pub(crate) async fn serve(sink: &mut BoxWireSink, source: &mut BoxWireStream, open: Request) {
    match session(sink, source, open).await {
        Ok(terminal) => {
            let _ = deliver(sink, terminal).await;
        }
        Err(DISCONNECTED) => {}
        Err(code) => reject(sink, code).await,
    }
}

fn stop(request: &Request) -> Option<Event> {
    match request {
        Request::Cancel => Some(Event::Cancelled),
        Request::Interrupt => Some(Event::Interrupted),
        _ => None,
    }
}

async fn session(
    sink: &mut BoxWireSink,
    source: &mut BoxWireStream,
    open: Request,
) -> Result<Event> {
    open.validate().map_err(|_| "invalid_request")?;
    let Request::Open {
        provider, formats, ..
    } = open
    else {
        return Err("invalid_request");
    };
    let _slot = SESSIONS.try_acquire().map_err(|_| "busy")?;
    // Even DNS, TLS and a stalled format negotiation must be cancellable.
    let setup = async {
        let target = Target::resolve(nuo_host::paths::get().config_dir, provider).await?;
        let (socket, format) = target.connect(formats).await?;
        Result::Ok((target, socket, format))
    };
    let (target, mut socket, format) = tokio::select! {
        biased;
        request = receive(source) => return stop(&request?).ok_or(PROTOCOL),
        result = timeout(Duration::from_secs(8), setup) => result.map_err(|_| TIMEOUT)??,
    };
    deliver(sink, Event::Ready { format }).await?;
    let mut flow = Flow::new(format);
    let mut idle = Instant::now() + IDLE;
    let mut check = Instant::now() + CHECK_INTERVAL;
    loop {
        tokio::select! {
            biased;
            _ = sleep_until(flow.deadline(idle)) => return Err(TIMEOUT),
            request = receive(source) => {
                let request = request?;
                if let Some(terminal) = stop(&request) {
                    // The local decision is final, regardless of peer cooperation.
                    let _ = timeout(Duration::from_millis(50), provider::send(&mut socket, &request)).await;
                    return Ok(terminal);
                }
                flow.owner(&request)?;
                if matches!(request, Request::Audio { .. }) {
                    check_grant(&target).await?;
                }
                timeout(WRITE_TIMEOUT, provider::send(&mut socket, &request))
                    .await.map_err(|_| TIMEOUT)??;
            }
            _ = sleep_until(check) => {
                check_grant(&target).await?;
                check = Instant::now() + CHECK_INTERVAL;
                continue;
            }
            event = provider::next(&mut socket) => {
                let Some(event) = event? else { continue };
                flow.provider(&event)?;
                if event == Event::Ended {
                    return Ok(event);
                }
                if matches!(event, Event::Audio { .. }) {
                    check_grant(&target).await?;
                }
                deliver(sink, event).await?;
            }
        }
        idle = Instant::now() + IDLE;
    }
}

async fn check_grant(target: &Target) -> Result<()> {
    timeout(WRITE_TIMEOUT, target.check())
        .await
        .map_err(|_| DENIED)?
}
