//! Durable, owner-only media generation. All HTTP work runs in a single
//! daemon-owned pump. The owner connection can disappear at any time.
mod provider;
mod store;

use futures::{StreamExt, stream};
use nuo_protocol::media::Request;
use provider::{Error, Status};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use store::{Store, Work};
use tokio::{sync::Notify, time::Instant};
use tokio_util::sync::CancellationToken;

#[derive(Clone)]
pub(crate) struct Service {
    store: Arc<Mutex<Store>>,
    wake: Arc<Notify>,
    cancel_wake: Arc<Notify>,
}

impl Default for Service {
    fn default() -> Self {
        let paths = nuo_host::paths::get();
        Self {
            store: Arc::new(Mutex::new(Store::new(
                paths.data_dir.join("media"),
                paths.config_dir,
            ))),
            wake: Arc::default(),
            cancel_wake: Arc::default(),
        }
    }
}

impl Service {
    pub fn has_work(&self) -> bool {
        self.store.try_lock().map_or(true, |store| store.has_work())
    }

    async fn transaction<T: Send + 'static>(
        &self,
        op: impl FnOnce(&mut Store) -> Result<T, String> + Send + 'static,
    ) -> Result<T, String> {
        let store = self.store.clone();
        tokio::task::spawn_blocking(move || {
            let mut store = store.lock().map_err(|_| "media store unavailable")?;
            op(&mut store)
        })
        .await
        .map_err(|_| "media operation interrupted")?
    }

    pub async fn manage(&self, request: Request) -> Result<String, String> {
        let wake = self.wake.clone();
        let cancel = self.cancel_wake.clone();
        self.transaction(move |store| {
            let submitting = matches!(request, Request::Submit { .. });
            let cancelling = matches!(request, Request::Cancel { .. });
            let idle = !store.has_work();
            let result = store.manage(request);
            // Wake even if the caller disconnected during the durable write.
            if (submitting || idle) && store.has_work() {
                wake.notify_one();
            }
            if cancelling || (idle && store.has_work()) {
                cancel.notify_one();
            }
            result
        })
        .await
    }

    pub fn start(&self, shutdown: CancellationToken) -> tokio::task::JoinHandle<()> {
        let service = self.clone();
        tokio::spawn(async move {
            tokio::select! {
                biased;
                _ = shutdown.cancelled() => {},
                _ = async { tokio::join!(service.run(), service.run_cancellations()); } => {}
            }
        })
    }

    // A slow GET must not delay DELETE, including when all normal slots
    // are busy. Wait for a PUT in progress before trying to cancel its job.
    async fn run_cancellations(&self) {
        loop {
            let ids = match self.transaction(Store::cancellations).await {
                Ok(ids) => ids,
                Err(_) => {
                    tokio::time::sleep(Duration::from_secs(5)).await;
                    continue;
                }
            };
            if ids.is_empty() {
                self.cancel_wake.notified().await;
                continue;
            }
            stream::iter(ids)
                .for_each_concurrent(4, |id| async move {
                    if let Err(error) = self.cancel(id).await {
                        tracing::warn!(%error,"media cancellation failed");
                    }
                })
                .await;
            tokio::select! {
                _ = self.cancel_wake.notified() => {},
                _ = tokio::time::sleep(Duration::from_secs(1)) => {},
            }
        }
    }

    async fn cancel(&self, id: String) -> Result<(), String> {
        let key = id.clone();
        let Some(target) = self.transaction(move |s| s.cancel_target(&key)).await? else {
            return Ok(());
        };
        let confirmed = match provider::cancel(&target.endpoint, &id).await {
            Ok(()) => true,
            Err(Error::Invalid) => false,
            Err(Error::Unavailable) => return Ok(()),
        };
        self.transaction(move |s| s.cancelled(&id, confirmed)).await
    }

    async fn run(&self) {
        let mut sweep = Instant::now();
        loop {
            let now = Instant::now();
            if now >= sweep {
                if let Err(error) = self.transaction(|store| store.purge()).await {
                    tracing::warn!(%error, "media retention sweep failed");
                }
                sweep = now + Duration::from_secs(3600);
            }
            let jobs = match self.transaction(Store::pending).await {
                Ok(ids) => ids,
                Err(error) => {
                    tracing::warn!(%error, "media recovery failed");
                    tokio::time::sleep(Duration::from_secs(5)).await;
                    continue;
                }
            };
            // A job has at most one generation step in progress. Bound concurrent
            // downloads and leave owner reads/cancellations independent of I/O.
            stream::iter(jobs)
                .for_each_concurrent(4, |id| async move {
                    if let Err(error) = self.advance(id).await {
                        tracing::warn!(%error, "media transition failed");
                    }
                })
                .await;
            let next = if self.has_work() {
                Instant::now() + Duration::from_secs(1)
            } else {
                sweep
            };
            tokio::select! {
                _ = self.wake.notified() => {},
                _ = tokio::time::sleep_until(next) => {},
            }
        }
    }

    async fn advance(&self, id: String) -> Result<(), String> {
        let key = id.clone();
        let work = self.transaction(move |s| s.claim(&key)).await?;
        let (target, status, bytes) = match work {
            None => return Ok(()),
            Some(Work::Submit(target, prompt)) => {
                let result =
                    provider::submit(&target.endpoint, &id, &target.model, target.kind, &prompt)
                        .await;
                let key = id.clone();
                self.transaction(move |s| {
                    s.submitted(&key);
                    Ok(())
                })
                .await?;
                self.cancel_wake.notify_one();
                match result {
                    // If the response was lost, query the original ID next.
                    Ok(()) | Err(Error::Unavailable) => return Ok(()),
                    Err(Error::Invalid) => (target, Status::Failed, None),
                }
            }
            Some(Work::Poll(target)) => {
                let status = match provider::poll(&target.endpoint, &id).await {
                    Ok(Status::Pending) | Err(Error::Unavailable) => return Ok(()),
                    Err(Error::Invalid) => Status::Failed,
                    Ok(status) => status,
                };
                if status == Status::Ready {
                    let key = id.clone();
                    let expected = target.clone();
                    if !self
                        .transaction(move |s| s.can_fetch(&key, &expected))
                        .await?
                    {
                        return Ok(());
                    }
                    match provider::content(&target.endpoint, &id, target.kind).await {
                        Ok(data) => (target, status, Some(data)),
                        Err(Error::Invalid) => (target, Status::Failed, None),
                        Err(Error::Unavailable) => return Ok(()),
                    }
                } else {
                    (target, status, None)
                }
            }
        };
        self.transaction(move |s| s.finish(&id, &target, status, bytes))
            .await
    }
}
