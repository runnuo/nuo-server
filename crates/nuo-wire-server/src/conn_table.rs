//! Admission and shutdown of live connections.
use std::collections::HashMap;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

/// How long a draining server waits, per connection, for the client to
/// complete the closing handshake after it is sent `Close(1001 GoingAway)`.
pub const DRAIN_CLOSE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(1);

/// The registry of open client connections. Handled uniformly so
/// draining and idle-exit inspect one table rather than each protocol having
/// its own tracking. Connection tasks carry a cancellation token stored here
/// so `drain()` can request an orderly disconnect (`Close(1001 GoingAway)`)
/// instead of vanishing under it. Connections remove themselves on exit.
#[derive(Clone)]
pub struct ConnTable {
    inner: Arc<std::sync::Mutex<ConnTableInner>>,
    notify: Arc<tokio::sync::Notify>,
    tcp_slots: Arc<tokio::sync::Semaphore>,
}

impl Default for ConnTable {
    fn default() -> Self {
        Self {
            inner: Arc::new(std::sync::Mutex::new(ConnTableInner::default())),
            notify: Arc::new(tokio::sync::Notify::new()),
            tcp_slots: Arc::new(tokio::sync::Semaphore::new(128)),
        }
    }
}

#[derive(Default)]
struct ConnTableInner {
    next_id: u64,
    conns: HashMap<u64, CancellationToken>,
}

impl ConnTable {
    pub fn new() -> Self {
        Self::default()
    }

    /// Bound TCP work before classification. Local IPC remains available for recovery.
    pub fn admit_tcp(&self) -> Option<tokio::sync::OwnedSemaphorePermit> {
        self.tcp_slots.clone().try_acquire_owned().ok()
    }

    pub fn register(&self) -> (u64, CancellationToken) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.next_id += 1;
        let id = inner.next_id;
        let token = CancellationToken::new();
        inner.conns.insert(id, token.clone());
        (id, token)
    }

    pub fn unregister(&self, id: u64) {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .conns
            .remove(&id);
        self.notify.notify_waiters();
    }

    /// Wait up to `budget` for live connections to flush and exit cleanly on
    /// their own (e.g., after `ServerPhase::Failed` closes each session loop),
    /// then cancel any remaining stragglers. Returns immediately when 0
    /// connections are active.
    pub async fn wait_empty_or_cancel(&self, budget: std::time::Duration) {
        let deadline = tokio::time::Instant::now() + budget;
        loop {
            let changed = self.notify.notified();
            if self.is_empty() {
                return;
            }
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                break;
            }
            let _ = tokio::time::timeout(remaining, changed).await;
        }
        let tokens: Vec<CancellationToken> = {
            let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.conns.values().cloned().collect()
        };
        for token in &tokens {
            token.cancel();
        }
    }

    /// Signal every live connection to close, and wait (up to
    /// [`DRAIN_CLOSE_TIMEOUT`]) for the connection tasks to observe it.
    pub async fn drain(&self) {
        self.drain_with_budget(DRAIN_CLOSE_TIMEOUT).await;
    }

    /// Signal every live connection to close and wait up to `budget` for all
    /// connection tasks to flush and unregister cleanly.
    pub async fn drain_with_budget(&self, budget: std::time::Duration) {
        let tokens: Vec<CancellationToken> = {
            let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.conns.values().cloned().collect()
        };
        for token in &tokens {
            token.cancel();
        }
        let deadline = tokio::time::Instant::now() + budget;
        while tokio::time::Instant::now() < deadline {
            let remaining = {
                let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                inner.conns.len()
            };
            if remaining == 0 {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        tracing::warn!(
            connections = self
                .inner
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .conns
                .len(),
            "serve: connections did not close within the drain window"
        );
    }

    /// Number of live connections (the idle-exit probe counts these).
    pub fn len(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .conns
            .len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[test]
fn tcp_slots_are_shared_and_released_on_drop() {
    let table = ConnTable::new();
    let slots: Vec<_> = (0..128)
        .map(|_| table.clone().admit_tcp().unwrap())
        .collect();
    assert!(table.admit_tcp().is_none());
    drop(slots);
    assert!(table.admit_tcp().is_some());
}
