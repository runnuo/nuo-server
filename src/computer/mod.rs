//! Owner-controlled computer use. The only target is an isolated, in-memory
//! form. The provider has no path to the owner's desktop or input devices.
mod flow;

use crate::providers::{grants, stream};
use flow::{Observation, Reply, WINDOW};
use futures::{SinkExt, StreamExt};
use nuo_protocol::{
    computer::{Event, Request, Surface},
    wire::{Wire, WireFrame},
};
use nuo_wire_server::wire_channel::{BoxWireSink, BoxWireStream};
use std::path::PathBuf;
use stream::Socket;
use tokio::{
    sync::Semaphore,
    time::{Duration, Instant, sleep_until, timeout},
};

type Result<T> = std::result::Result<T, &'static str>;
const PROTOCOL: &str = "protocol";
const DENIED: &str = "denied";
const TIMEOUT: &str = "timeout";
const DISCONNECTED: &str = "disconnected";
const IO_TIMEOUT: Duration = Duration::from_secs(1);
const CHECK_INTERVAL: Duration = Duration::from_millis(250);
static SESSIONS: Semaphore = Semaphore::const_new(8);

#[derive(PartialEq, Eq)]
struct Target {
    config: PathBuf,
    provider: String,
    digest: String,
    url: String,
    model: String,
}

impl Target {
    async fn resolve(config: PathBuf, provider: String) -> Result<Self> {
        tokio::task::spawn_blocking(move || {
            let plugin = grants::computer(&config, &provider)?;
            let suffix = plugin.manifest.root_url.strip_prefix("http")?;
            Some(Self {
                config,
                provider,
                digest: plugin.content_digest,
                url: format!("ws{suffix}/computer"),
                model: plugin.manifest.computer?.model,
            })
        })
        .await
        .map_err(|_| DENIED)?
        .ok_or(DENIED)
    }

    async fn check(&self) -> Result<()> {
        let current = timeout(
            IO_TIMEOUT,
            Self::resolve(self.config.clone(), self.provider.clone()),
        )
        .await
        .map_err(|_| DENIED)??;
        if *self != current {
            return Err(DENIED);
        }
        Ok(())
    }
}

async fn receive(source: &mut BoxWireStream) -> Result<Request> {
    match source.next().await {
        Some(Ok(WireFrame::Wire(Wire::Computer { request }))) => {
            request.validate().map_err(|_| PROTOCOL)?;
            Ok(request)
        }
        Some(Ok(_)) => Err(PROTOCOL),
        _ => Err(DISCONNECTED),
    }
}

async fn deliver(sink: &mut BoxWireSink, event: Event) -> Result<()> {
    timeout(IO_TIMEOUT, sink.send(Wire::ComputerEvent { event }))
        .await
        .map_err(|_| DISCONNECTED)?
        .map_err(|_| DISCONNECTED)
}

pub(crate) async fn reject(sink: &mut BoxWireSink, code: &str) {
    let _ = deliver(sink, Event::Error { code: code.into() }).await;
}

pub(crate) async fn serve(sink: &mut BoxWireSink, source: &mut BoxWireStream, open: Request) {
    match session(sink, source, open).await {
        Ok(surface) => {
            let _ = deliver(sink, Event::Ended { surface }).await;
        }
        Err(DISCONNECTED) => {}
        Err(code) => reject(sink, code).await,
    }
}

async fn session(
    sink: &mut BoxWireSink,
    source: &mut BoxWireStream,
    open: Request,
) -> Result<Surface> {
    open.validate().map_err(|_| "invalid_request")?;
    let Request::Open {
        provider,
        mut surface,
        observe,
        operate,
        ..
    } = open
    else {
        return Err("invalid_request");
    };
    let _permit = SESSIONS.try_acquire().map_err(|_| "busy")?;
    let mut owner = Owner {
        sink,
        source,
        surface: &mut surface,
    };
    // The automation future exclusively owns the provider socket and review.
    // Both are gone before we acknowledge takeover. Manual mode cannot resume it.
    if matches!(
        owner.automate(provider, &observe, &operate).await?,
        Exit::Takeover
    ) {
        owner.manual().await?;
    }
    Ok(surface)
}

enum Exit {
    Takeover,
    Finish,
}

fn stop(request: Request) -> Result<Exit> {
    match request {
        Request::Takeover => Ok(Exit::Takeover),
        Request::Finish => Ok(Exit::Finish),
        _ => Err(PROTOCOL),
    }
}

struct Owner<'a> {
    sink: &'a mut BoxWireSink,
    source: &'a mut BoxWireStream,
    surface: &'a mut Surface,
}

impl Owner<'_> {
    async fn manual(&mut self) -> Result<()> {
        deliver(
            self.sink,
            Event::TakenOver {
                surface: self.surface.clone(),
            },
        )
        .await?;
        loop {
            let request = timeout(Duration::from_secs(300), receive(self.source))
                .await
                .map_err(|_| TIMEOUT)??;
            match request {
                Request::Manual { operation } => {
                    self.surface.apply(&operation).map_err(|_| DENIED)?;
                    self.applied().await?;
                }
                Request::Finish => return Ok(()),
                _ => return Err(PROTOCOL),
            }
        }
    }

    async fn applied(&mut self) -> Result<()> {
        deliver(
            self.sink,
            Event::Applied {
                surface: self.surface.clone(),
            },
        )
        .await
    }

    async fn automate(
        &mut self,
        provider: String,
        observe: &[String],
        operate: &[String],
    ) -> Result<Exit> {
        let setup = async {
            let target = Target::resolve(nuo_host::paths::get().config_dir, provider).await?;
            let socket = stream::connect(&target.url, 8192).await?;
            Result::Ok((target, socket))
        };
        let (target, mut socket) = tokio::select! {
            biased;
            command = receive(self.source) => return stop(command?),
            result = timeout(Duration::from_secs(8), setup) => result.map_err(|_| TIMEOUT)??,
        };
        let mut edits = 0;
        loop {
            let observation = Observation::new(&target.model, self.surface, observe, operate)?;
            let publish = async {
                target.check().await?;
                timeout(IO_TIMEOUT, stream::send(&mut socket, &observation))
                    .await
                    .map_err(|_| TIMEOUT)?
            };
            tokio::select! {
                biased;
                command = receive(self.source) => return stop(command?),
                result = publish => result?,
            }
            let reply =
                match wait(self.source, &mut socket, &target, Instant::now() + WINDOW).await? {
                    Input::Owner(command) => return stop(command),
                    Input::Provider(reply) => reply,
                };
            target.check().await?;
            let Some(review) = observation.review(self.surface, reply, edits)? else {
                return Ok(Exit::Finish);
            };
            deliver(self.sink, review.event()).await?;
            let ticket = match wait(self.source, &mut socket, &target, review.deadline).await? {
                Input::Owner(Request::Approve { ticket }) => ticket,
                Input::Owner(command) => return stop(command),
                Input::Provider(_) => return Err(PROTOCOL),
            };
            // A queued disconnect or second proposal invalidates this review.
            // No host action is invoked, even for an approved edit.
            let check = target.check();
            tokio::pin!(check);
            loop {
                tokio::select! {
                    biased;
                    command = receive(self.source) => return stop(command?),
                    _ = sleep_until(review.deadline) => return Err(TIMEOUT),
                    incoming = stream::next::<Reply>(&mut socket) => {
                        if incoming?.is_some() { return Err(PROTOCOL); }
                    }
                    result = &mut check => { result?; break; }
                }
            }
            review.apply(&ticket, self.surface)?;
            edits += 1;
            self.applied().await?;
        }
    }
}

enum Input {
    Owner(Request),
    Provider(Reply),
}

/// A stalled peer cannot delay takeover, extend a ticket or keep a revoked
/// stream alive. Ping/pong traffic never resets an application deadline.
async fn wait(
    source: &mut BoxWireStream,
    socket: &mut Socket,
    target: &Target,
    deadline: Instant,
) -> Result<Input> {
    let mut next_check = Instant::now() + CHECK_INTERVAL;
    loop {
        tokio::select! {
            biased;
            _ = sleep_until(deadline) => return Err(TIMEOUT),
            command = receive(source) => return Ok(Input::Owner(command?)),
            _ = sleep_until(next_check) => {
                target.check().await?;
                next_check = Instant::now() + CHECK_INTERVAL;
            }
            incoming = stream::next(socket) => {
                if let Some(reply) = incoming? { return Ok(Input::Provider(reply)); }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nuo_host::fsutil::atomic_write_bytes;

    #[tokio::test]
    async fn the_original_installation_and_dedicated_grant_must_still_match() {
        const MANIFEST: &str =
            "id='desk'\nroot_url='https://example.test/v1'\n[computer]\nmodel='form-1'\n";
        const GRANT: &[u8] = b"[[grants]]\nprovider='desk'\nendpoint='https://example.test/v1'\n";
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path();
        let package = config.join("providers/desk/provider.toml");
        let grant = config.join("computer.toml");
        let resolve = || Target::resolve(config.into(), "desk".into());
        atomic_write_bytes(&package, MANIFEST.as_bytes()).unwrap();
        for file in ["voice.toml", "media.toml"] {
            atomic_write_bytes(&config.join(file), GRANT).unwrap();
        }
        assert!(matches!(resolve().await, Err(DENIED)));
        atomic_write_bytes(&grant, GRANT).unwrap();
        let target = resolve().await.unwrap();
        assert_eq!(target.url, "wss://example.test/v1/computer");
        target.check().await.unwrap();
        atomic_write_bytes(&grant, &[GRANT, GRANT].concat()).unwrap();
        assert_eq!(target.check().await, Err(DENIED));
        atomic_write_bytes(&grant, GRANT).unwrap();
        atomic_write_bytes(&package, format!("{MANIFEST}# changed\n").as_bytes()).unwrap();
        assert_eq!(target.check().await, Err(DENIED));
        let revised = resolve().await.unwrap();
        std::fs::remove_file(grant).unwrap();
        assert_eq!(revised.check().await, Err(DENIED));
    }
}
