//! The proxy provider and its diagnostic capture plumbing.

use async_trait::async_trait;
use futures::{
    Stream,
    stream::{BoxStream, StreamExt},
};
use nuo_protocol::{ModelRequest, Provider, ProviderStreamEvent};
use serde::Serialize;
use std::{
    path::PathBuf,
    pin::Pin,
    sync::{
        Arc, RwLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    task::{Context, Poll},
    time::Instant,
};

pub struct ProxyProvider {
    pub holder: Arc<RwLock<Arc<dyn Provider>>>,
    /// Whether `/debug trace` is armed. Read on every call so the
    /// toggle takes effect for the very next round-trip.
    debug_enabled: Arc<AtomicBool>,
    /// Dump directory while capture is on; `None` when off.
    debug_dir: Arc<std::sync::Mutex<Option<PathBuf>>>,
    /// Monotonic counter for unique filenames within the same millisecond.
    debug_seq: Arc<AtomicU64>,
}

impl ProxyProvider {
    pub fn set_debug_capture(&self, enabled: bool, dir: PathBuf) {
        self.debug_enabled.store(enabled, Ordering::SeqCst);
        *self
            .debug_dir
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = if enabled { Some(dir) } else { None };
    }

    pub fn debug_capture_enabled(&self) -> bool {
        self.debug_enabled.load(Ordering::SeqCst)
    }

    pub fn new(holder: Arc<RwLock<Arc<dyn Provider>>>) -> Self {
        Self {
            holder,
            debug_enabled: Arc::new(AtomicBool::new(false)),
            debug_dir: Arc::new(std::sync::Mutex::new(None)),
            debug_seq: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Keep pricing, capabilities and execution on the same route for one
    /// metered child. Trace settings and sequence numbers remain session-wide.
    pub(crate) fn pinned(&self) -> Arc<Self> {
        let provider = self
            .holder
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        Arc::new(Self {
            holder: Arc::new(RwLock::new(provider)),
            debug_enabled: self.debug_enabled.clone(),
            debug_dir: self.debug_dir.clone(),
            debug_seq: self.debug_seq.clone(),
        })
    }

    /// Resolve a capture record for the upcoming call, or `None` when capture
    /// is off. Clones the request messages once (only when armed) so the call
    /// can still move the originals into the inner provider.
    fn begin_capture(
        &self,
        provider: &str,
        model: &str,
        kind: &'static str,
        request: &ModelRequest,
    ) -> Option<PendingCapture> {
        if !self.debug_enabled.load(Ordering::SeqCst) {
            return None;
        }
        let dir = self
            .debug_dir
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()?;
        Some(PendingCapture {
            provider: provider.to_string(),
            model: model.to_string(),
            kind,
            dir,
            request: request.clone(),
            seq: self.debug_seq.fetch_add(1, Ordering::SeqCst),
        })
    }
}

#[async_trait]
impl Provider for ProxyProvider {
    /// Delegate to the currently active inner provider so attribution tracks
    /// the live provider even after a mid-session `/models` switch.
    fn provider_id(&self) -> String {
        self.holder
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .provider_id()
    }

    fn model(&self) -> String {
        self.holder
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .model()
    }

    fn wire_protocol(&self) -> Option<nuo_protocol::WireProtocol> {
        self.holder
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .wire_protocol()
    }

    fn effort(&self) -> Option<nuo_protocol::effort::Effort> {
        self.holder
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .effort()
    }

    fn model_capabilities(&self) -> nuo_protocol::ModelCapabilities {
        self.holder
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .model_capabilities()
    }

    fn prompt_hints(&self) -> nuo_protocol::ProviderPromptHints {
        self.holder
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .prompt_hints()
    }

    fn route_fingerprint(&self) -> nuo_protocol::RouteFingerprint {
        self.holder
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .route_fingerprint()
    }

    fn continuation_mode(&self) -> nuo_protocol::ContinuationMode {
        self.holder
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .continuation_mode()
    }

    fn retry_profile(&self) -> nuo_protocol::RetryProfile {
        self.holder
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .retry_profile()
    }

    async fn chat(
        &self,
        request: &ModelRequest,
    ) -> Result<nuo_protocol::ProviderCompletion, nuo_protocol::ProviderError> {
        let p = self
            .holder
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        let provider_id = p.provider_id();
        let model = p.model();
        let started = Instant::now();
        let capture = self.begin_capture(&provider_id, &model, "chat", request);
        let result = p.chat(request).await;
        if let Some(capture) = capture {
            let item = match &result {
                Ok(completion) => serde_json::json!({
                    "status": "ok",
                    "duration_ms": started.elapsed().as_millis() as u64,
                    "completion": completion,
                }),
                Err(error) => serde_json::json!({
                    "status": "error",
                    "duration_ms": started.elapsed().as_millis() as u64,
                    "error": error,
                }),
            };
            write_capture(&capture, &[item]);
        }
        result
    }
    async fn stream_chat(
        &self,
        request: &ModelRequest,
        telemetry: nuo_protocol::TransportTelemetry,
    ) -> Result<
        BoxStream<'static, Result<String, nuo_protocol::ProviderError>>,
        nuo_protocol::ProviderError,
    > {
        let p = self
            .holder
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        let provider_id = p.provider_id();
        let model = p.model();
        let capture = self.begin_capture(&provider_id, &model, "stream_chat", request);
        let stream = p.stream_chat(request, telemetry).await;
        match (capture, stream) {
            (Some(capture), Err(error)) => {
                write_capture(
                    &capture,
                    &[serde_json::json!({ "status": "error", "error": error })],
                );
                Err(error)
            }
            (Some(capture), Ok(stream)) => Ok(CapturedStream {
                inner: stream,
                items: Vec::new(),
                capture,
            }
            .boxed()),
            (None, Ok(stream)) => Ok(stream),
            (None, Err(error)) => Err(error),
        }
    }
    async fn stream_chat_events(
        &self,
        request: &ModelRequest,
        telemetry: nuo_protocol::TransportTelemetry,
    ) -> Result<
        BoxStream<'static, Result<ProviderStreamEvent, nuo_protocol::ProviderError>>,
        nuo_protocol::ProviderError,
    > {
        let p = self
            .holder
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        let provider_id = p.provider_id();
        let model = p.model();
        let capture = self.begin_capture(&provider_id, &model, "stream_chat_events", request);
        let stream = p.stream_chat_events(request, telemetry).await;
        match (capture, stream) {
            (Some(capture), Err(error)) => {
                write_capture(
                    &capture,
                    &[serde_json::json!({ "status": "error", "error": error })],
                );
                Err(error)
            }
            (Some(capture), Ok(stream)) => Ok(CapturedStream {
                inner: stream,
                items: Vec::new(),
                capture,
            }
            .boxed()),
            (None, Ok(stream)) => Ok(stream),
            (None, Err(error)) => Err(error),
        }
    }

    /// Delegate usage support to the live inner provider so attribution tracks
    /// the active provider even after a mid-session `/models` swap.
    fn usage_supported(&self) -> bool {
        self.holder
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .usage_supported()
    }

    fn supports_parallel_tool_calls(&self) -> bool {
        self.holder
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .supports_parallel_tool_calls()
    }
}

// /debug trace

/// A queued capture record awaiting its response. Held across the inner call
/// (for `chat`) or inside a [`CapturedStream`] (for the streaming paths) and
/// flushed once the round-trip is complete.
struct PendingCapture {
    provider: String,
    model: String,
    kind: &'static str,
    dir: PathBuf,
    request: ModelRequest,
    seq: u64,
}

/// Stream wrapper that tees every item into a buffer and flushes a single
/// capture file on drop — so one streaming round-trip yields one complete JSON
/// file, whether the stream ran to completion, errored, or was cancelled
/// mid-stream (a cancelled stream simply writes whatever was collected).
///
/// The wrapper is `Unpin`: its only pinned field (`inner: BoxStream`) is a
/// `Pin<Box<…>>`, which is itself `Unpin`, so `Pin::new(&mut self.inner)` is
/// sound. This keeps `poll_next` free of unsafe.
struct CapturedStream<S> {
    inner: S,
    items: Vec<serde_json::Value>,
    capture: PendingCapture,
}

impl<S> Stream for CapturedStream<S>
where
    S: Stream + Unpin,
    S::Item: Serialize,
{
    type Item = S::Item;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        match Pin::new(&mut this.inner).poll_next(cx) {
            Poll::Ready(Some(item)) => {
                this.items
                    .push(serde_json::to_value(&item).unwrap_or(serde_json::Value::Null));
                Poll::Ready(Some(item))
            }
            other => other,
        }
    }
}

impl<S> Drop for CapturedStream<S> {
    fn drop(&mut self) {
        write_capture(&self.capture, &self.items);
    }
}

/// Serialize one capture record and write it atomically to the dump directory.
/// Failures are logged and swallowed: debug capture must never break a real
/// turn. Files are owner-only (`0o600`) via `atomic_write_bytes` — request
/// messages can carry pasted secrets, the same privacy profile as `/export`.
fn write_capture(capture: &PendingCapture, items: &[serde_json::Value]) {
    let timestamp = jiff::Timestamp::now();
    let record = serde_json::json!({
        "timestamp": timestamp.strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string(),
        "provider": capture.provider,
        "model": capture.model,
        "kind": capture.kind,
        "request": {
            "messages": &capture.request.messages,
            "tools": &capture.request.tool_specs,
        },
        "response": { "items": items },
    });
    let bytes = match serde_json::to_vec_pretty(&record) {
        Ok(bytes) => bytes,
        Err(error) => {
            tracing::warn!(%error, "network capture serialize failed");
            return;
        }
    };
    let provider_slug = slug(&capture.provider);
    let model_slug = slug(&capture.model);
    let stamp = timestamp.strftime("%Y%m%d-%H%M%S%.3f");
    let file = capture.dir.join(format!(
        "{stamp}_{seq:04}_{provider_slug}_{model_slug}.json",
        seq = capture.seq,
    ));
    if let Err(error) = nuo_host::fsutil::atomic_write_bytes(&file, &bytes) {
        tracing::warn!(%error, file = %file.display(), "network capture write failed");
    }
    prune_capture_dir(&capture.dir);
}

/// How many capture files one directory keeps. A capture is the full request
/// context of one round-trip — on a long session each file is as big as the
/// context itself, so an armed `/debug trace` writing unbounded captures
/// grows the data dir faster than everything else combined. Debug data is
/// disposable by definition; the newest [`MAX_CAPTURE_FILES`] are plenty to
/// diagnose a provider issue.
pub(super) const MAX_CAPTURE_FILES: usize = 50;

/// Delete the oldest captures beyond [`MAX_CAPTURE_FILES`]. Names sort
/// chronologically (timestamp first), so a name sort is an age sort.
pub(super) fn prune_capture_dir(dir: &std::path::Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut names: Vec<String> = entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            (name.ends_with(".json") && e.file_type().is_ok_and(|t| !t.is_dir())).then_some(name)
        })
        .collect();
    if names.len() <= MAX_CAPTURE_FILES {
        return;
    }
    names.sort();
    let excess = names.len() - MAX_CAPTURE_FILES;
    for name in names.into_iter().take(excess) {
        let _ = std::fs::remove_file(dir.join(name));
    }
}

/// Lowercase alnum/hyphen filename component, empty -> `"anon"`.
fn slug(value: &str) -> String {
    let mut out: String = value
        .chars()
        .filter(|character| character.is_ascii_alphanumeric() || *character == '-')
        .map(|character| character.to_ascii_lowercase())
        .collect();
    if out.is_empty() {
        out.push_str("anon");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use nuo_protocol::{Message, Role};
    #[test]
    fn capture_prune_keeps_newest_max_files() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for i in 0..(MAX_CAPTURE_FILES + 5) {
            let name = format!("20260101-0000{i:02}.000_0001_anon_m.json");
            std::fs::write(root.join(name), b"x").unwrap();
        }
        // A foreign file must not count toward or be affected by retention.
        std::fs::write(root.join("notes.txt"), b"x").unwrap();

        prune_capture_dir(root);

        let mut remaining: Vec<String> = std::fs::read_dir(root)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        remaining.sort();
        assert_eq!(remaining.len(), MAX_CAPTURE_FILES + 1);
        assert!(remaining.contains(&"notes.txt".to_string()));
        // The five oldest captures are gone; the newest survives.
        assert!(!remaining.contains(&"20260101-000000.000_0001_anon_m.json".to_string()));
        assert!(remaining.contains(&format!(
            "20260101-0000{}.000_0001_anon_m.json",
            MAX_CAPTURE_FILES + 4
        )));
    }

    #[test]
    fn capture_prune_is_noop_at_or_below_limit() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("20260101-000000.000_0001_anon_m.json"),
            b"x",
        )
        .unwrap();
        prune_capture_dir(dir.path());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    // /debug trace

    /// A provider whose `stream_chat_events` emits a fixed two-event sequence, so
    /// the streaming capture path can be exercised deterministically.
    struct TwoEventProvider;

    #[async_trait]
    impl Provider for TwoEventProvider {
        async fn chat(
            &self,
            _request: &nuo_protocol::ModelRequest,
        ) -> Result<nuo_protocol::ProviderCompletion, nuo_protocol::ProviderError> {
            Ok(nuo_protocol::ProviderCompletion::message(Message::new(
                Role::Assistant,
                "done",
            )))
        }
        async fn stream_chat(
            &self,
            _request: &nuo_protocol::ModelRequest,
            _telemetry: nuo_protocol::TransportTelemetry,
        ) -> Result<
            BoxStream<'static, Result<String, nuo_protocol::ProviderError>>,
            nuo_protocol::ProviderError,
        > {
            Err(nuo_protocol::ProviderError::new(
                "mock",
                nuo_protocol::ProviderErrorKind::Other,
                "stream_chat path not used by this test",
            ))
        }
        async fn stream_chat_events(
            &self,
            _request: &nuo_protocol::ModelRequest,
            _telemetry: nuo_protocol::TransportTelemetry,
        ) -> Result<
            BoxStream<'static, Result<ProviderStreamEvent, nuo_protocol::ProviderError>>,
            nuo_protocol::ProviderError,
        > {
            Ok(Box::pin(futures::stream::iter([
                Ok(ProviderStreamEvent::TextDelta("hel".to_string())),
                Ok(ProviderStreamEvent::TextDelta("lo".to_string())),
            ])))
        }
    }

    fn capture_dir() -> std::path::PathBuf {
        std::env::temp_dir().join(format!("nuo-capture-{}", uuid::Uuid::new_v4()))
    }

    #[test]
    fn metered_child_retains_its_route_across_a_session_switch() {
        let initial: Arc<dyn Provider> = Arc::new(TwoEventProvider);
        let proxy = ProxyProvider::new(Arc::new(RwLock::new(initial.clone())));
        let child = proxy.pinned();
        *proxy.holder.write().unwrap() = Arc::new(TwoEventProvider);
        assert!(Arc::ptr_eq(&child.holder.read().unwrap(), &initial));
        assert!(!Arc::ptr_eq(
            &proxy.pinned().holder.read().unwrap(),
            &initial
        ));
        proxy.set_debug_capture(true, capture_dir());
        assert!(child.debug_capture_enabled());
        assert!(Arc::ptr_eq(&child.debug_seq, &proxy.debug_seq));
    }

    #[tokio::test]
    async fn debug_trace_writes_one_file_per_chat() {
        use std::sync::{Arc, RwLock};

        let dir = capture_dir();
        let holder: Arc<RwLock<Arc<dyn Provider>>> =
            Arc::new(RwLock::new(Arc::new(TwoEventProvider)));
        let proxy = ProxyProvider::new(holder);

        // Off by default, and a call while off writes nothing.
        assert!(!proxy.debug_capture_enabled());
        proxy
            .chat(&nuo_protocol::ModelRequest::new(vec![Message::new(
                Role::User,
                "hi",
            )]))
            .await
            .unwrap();
        let off_count = std::fs::read_dir(&dir).map(|entries| entries.count()).ok();
        assert_eq!(off_count, None, "no directory created while capture is off");

        // Arming creates exactly one JSON file per round-trip on the chat path.
        proxy.set_debug_capture(true, dir.clone());
        assert!(proxy.debug_capture_enabled());
        proxy
            .chat(&nuo_protocol::ModelRequest::new(vec![Message::new(
                Role::User,
                "hello",
            )]))
            .await
            .unwrap();
        proxy
            .chat(&nuo_protocol::ModelRequest::new(vec![Message::new(
                Role::User,
                "again",
            )]))
            .await
            .unwrap();
        let entries: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(entries.len(), 2, "one file per round-trip");
        for entry in entries {
            let value: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(entry.path()).unwrap()).unwrap();
            assert_eq!(value["kind"], "chat");
            assert_eq!(value["provider"], "");
            assert_eq!(value["request"]["messages"][0]["role"], "User");
            assert_eq!(value["response"]["items"][0]["status"], "ok");
            assert_eq!(
                value["response"]["items"][0]["completion"]["message"]["role"],
                "Assistant"
            );
            assert_eq!(
                value["response"]["items"][0]["completion"]["message"]["content"],
                "done"
            );
        }

        // Disarming stops further writes.
        proxy.set_debug_capture(false, dir.clone());
        assert!(!proxy.debug_capture_enabled());
        proxy
            .chat(&nuo_protocol::ModelRequest::new(vec![Message::new(
                Role::User,
                "after off",
            )]))
            .await
            .unwrap();
        let after: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(after.len(), 2, "no new file after disabling");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn debug_trace_aggregates_a_full_stream_into_one_file() {
        use futures::StreamExt;
        use std::sync::{Arc, RwLock};

        let dir = capture_dir();
        let holder: Arc<RwLock<Arc<dyn Provider>>> =
            Arc::new(RwLock::new(Arc::new(TwoEventProvider)));
        let proxy = ProxyProvider::new(holder);
        proxy.set_debug_capture(true, dir.clone());

        // Drive the stream fully; on completion the wrapper drops and flushes the
        // aggregated record.
        let stream = proxy
            .stream_chat_events(
                &nuo_protocol::ModelRequest::new(vec![Message::new(Role::User, "hi")]),
                nuo_protocol::TransportTelemetry::default(),
            )
            .await
            .unwrap();
        let items: Vec<_> = stream.collect::<Vec<_>>().await;
        assert_eq!(items.len(), 2);

        let entries: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(entries.len(), 1, "one streaming round-trip -> one file");
        let value: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(entries[0].path()).unwrap()).unwrap();
        assert_eq!(value["kind"], "stream_chat_events");
        let captured = value["response"]["items"].as_array().unwrap();
        assert_eq!(captured.len(), 2);
        assert_eq!(captured[0]["Ok"]["TextDelta"], "hel");
        assert_eq!(captured[1]["Ok"]["TextDelta"], "lo");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
