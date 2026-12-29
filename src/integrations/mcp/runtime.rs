//! Live MCP runtime state — the single source of truth for which configured
//! servers are connected, their per-server tools, and their connection status.
//!
//! At startup [`McpRuntime::start_background`] schedules every enabled `[mcp.<name>]`
//! server and publishes tools to a [`DynamicToolSink`]. Thereafter three async
//! mutators keep it live:
//!
//! - [`McpRuntime::set_enabled`] — the `/mcp` modal's `Space` toggle: connect or
//!   disconnect one server for the session (config.toml is not rewritten).
//! - [`McpRuntime::reconnect`] — the modal's `r` action: re-establish one
//!   server's connection on demand.
//! - [`McpRuntime::refresh_all`] — the periodic [`super::McpCatalog`]
//!   loop: reconnect every server.
//!
//! Every mutation publishes a complete snapshot for each server and updates a
//! synchronously-readable status table, so the session-context snapshot can
//! always reflect the current state.
use crate::security::workspace::WorkspaceSecurityStore;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use super::McpServerState;
use nuo_persistence::config::McpServerConfig;
use nuo_tool_sdk::DynamicToolSink;
use nuo_tool_sdk::Tool;

use tokio::sync::{Mutex, mpsc};

use super::{
    McpNotification, McpNotificationSink, McpServer, connect_server, reconnect_server,
    refresh_server_tools,
};

/// One configured server's live state. `server` is `None` while disabled or
/// when the last connect failed; `tools` is the server's current adapters
/// (empty unless connected).
#[derive(Clone)]
struct McpEntry {
    name: String,
    server: Option<Arc<McpServer>>,
    tools: Vec<Arc<dyn Tool>>,
    status: McpServerState,
}

impl McpEntry {
    fn initial_status(enabled: bool) -> McpServerState {
        if enabled {
            McpServerState::Connecting
        } else {
            McpServerState::Disabled
        }
    }

    /// A failed discovery must drop the connection too. Otherwise enabling
    /// the server becomes a no-op and old adapters can keep using its handle.
    fn update(&mut self, tools: Vec<Arc<dyn Tool>>, status: McpServerState) {
        if status != McpServerState::Connected
            && let Some(server) = self.server.take()
        {
            server.retire();
        }
        self.tools = tools;
        self.status = status;
    }
}

/// Outcome of [`McpRuntime::reconfigure`] — what the diff did, surfaced to the
/// caller (e.g. `/reload`) for user feedback.
#[derive(Debug, Clone, Default)]
pub struct ReconfigureReport {
    /// Servers that were added or changed, paired with whether the (re)connect
    /// succeeded.
    pub connected: Vec<(String, bool)>,
    /// Server names that were removed (no longer in config).
    pub removed: Vec<String>,
    /// Server names whose config was identical and were left untouched.
    pub unchanged: Vec<String>,
}

pub struct McpRuntime {
    security: Arc<WorkspaceSecurityStore>,
    /// All configured servers (`[mcp.*]`), by name — the source of truth for
    /// re-enabling a disabled server, which has no live handle to clone from,
    /// and for [`Self::reconfigure`] diffs when config is hot-reloaded. Behind
    /// a `RwLock` because `reconfigure` replaces the whole map while readers
    /// (`set_enabled` / `reconnect` / `refresh_all` / `Drop`) only need a
    /// borrow.
    configs: RwLock<HashMap<String, McpServerConfig>>,
    /// Per-server live state, name-sorted. Behind an async mutex because every
    /// mutator performs network I/O while holding it, which serializes a user
    /// toggle against the background refresh loop.
    entries: Mutex<Vec<McpEntry>>,
    /// Synchronously-readable status table (name → status, name-sorted), kept in
    /// step with `entries`. The session-context snapshot is built from a sync
    /// context, so it reads this rather than the async `entries` mutex.
    statuses: RwLock<Vec<(String, McpServerState)>>,
    /// Connector-neutral publication port implemented by the consuming agent.
    sink: Arc<dyn DynamicToolSink>,
    /// Server names whose catalog changed. The worker coalesces bursts and
    /// reconnects only the affected server.
    changes: Arc<std::sync::Mutex<HashSet<String>>>,
    change_tx: mpsc::Sender<()>,
    /// Taken by [`Self::spawn_list_change_worker`] exactly once. Keeping it in
    /// the runtime until then means a notification arriving before the worker
    /// starts is buffered rather than dropped.
    change_rx: std::sync::Mutex<Option<mpsc::Receiver<()>>>,
}

impl McpRuntime {
    /// Build a runtime that records every configured server but defers the
    /// actual connections to a background task. Every enabled server starts in
    /// the `Connecting` status (so the UI can show a spinner / "connecting…"
    /// row) with no tools; disabled servers are marked `Disabled` immediately.
    ///
    /// The returned runtime is ready to use the instant this returns. The
    /// caller should spawn [`McpRuntime::refresh_all`] in the background to
    /// perform the real concurrent connections and publish results into the
    /// dynamic tool sink + status table — without blocking the first frame.
    pub fn start_background(
        configs: HashMap<String, McpServerConfig>,
        sink: Arc<dyn DynamicToolSink>,
        security: Arc<WorkspaceSecurityStore>,
    ) -> Self {
        let mut names: Vec<String> = configs.keys().cloned().collect();
        names.sort();
        let entries: Vec<McpEntry> = names
            .iter()
            .map(|name| McpEntry {
                server: None,
                tools: Vec::new(),
                status: McpEntry::initial_status(configs[name].enabled),
                name: name.clone(),
            })
            .collect();
        // Seed the sync status table directly from the initial entries — no
        // background task has touched it yet, so there is nothing to lock.
        let statuses: Vec<(String, McpServerState)> =
            entries.iter().map(|e| (e.name.clone(), e.status)).collect();

        let (change_tx, change_rx) = mpsc::channel(1);
        let runtime = Self {
            security,
            configs: RwLock::new(configs),
            entries: Mutex::new(entries),
            statuses: RwLock::new(statuses),
            sink,
            changes: Arc::default(),
            change_tx,
            change_rx: std::sync::Mutex::new(Some(change_rx)),
        };
        for name in runtime
            .configs
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .keys()
        {
            runtime.sink.replace(&source_id(name), Vec::new());
        }
        runtime
    }

    /// A name-sorted snapshot of every configured server's connection status,
    /// readable synchronously (for the session-context snapshot).
    pub fn statuses_snapshot(&self) -> Vec<(String, McpServerState)> {
        self.with_statuses(|statuses| statuses.to_vec())
    }

    /// Read the installed tools and statuses in a single publication. The
    /// callback must be synchronous. Network I/O never holds this lock.
    pub(crate) fn with_statuses<T>(
        &self,
        read: impl FnOnce(&[(String, McpServerState)]) -> T,
    ) -> T {
        let statuses = self.statuses.read().unwrap_or_else(|e| e.into_inner());
        read(&statuses)
    }

    /// Enable or disable one server for the live session. Enabling connects it
    /// (or is a no-op when already connected); disabling drops its tools and
    /// closes the connection. Returns `Ok(())` once applied, or `Err` when the
    /// name is not configured.
    pub async fn set_enabled(&self, name: &str, enabled: bool) -> Result<(), String> {
        let mut entries = self.entries.lock().await;
        let Some(config) = self
            .configs
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(name)
            .cloned()
        else {
            return Err(format!("MCP server '{name}' is not configured."));
        };
        let Some(entry) = entries.iter_mut().find(|e| e.name == name) else {
            return Err(format!("MCP server '{name}' is not configured."));
        };

        if enabled {
            if entry.server.is_some() {
                return Ok(()); // already connected
            }
            *entry = connect_entry(name.to_string(), &config, &self.security).await;
        } else {
            entry.update(Vec::new(), McpServerState::Disabled);
        }
        if let Some(server) = &entry.server {
            self.attach_notifications(name, server).await;
        }
        self.publish(&entries);
        Ok(())
    }

    /// Re-establish one enabled server's connection from config, re-discovering
    /// its tools. A no-op for a disabled server. Returns `Err` when the name is
    /// not configured.
    pub async fn reconnect(&self, name: &str) -> Result<(), String> {
        let mut entries = self.entries.lock().await;
        let Some(config) = self
            .configs
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(name)
            .cloned()
        else {
            return Err(format!("MCP server '{name}' is not configured."));
        };
        let Some(entry) = entries.iter_mut().find(|e| e.name == name) else {
            return Err(format!("MCP server '{name}' is not configured."));
        };
        if entry.status == McpServerState::Disabled {
            return Ok(());
        }
        match &entry.server {
            // Connected: reset + re-discover through the existing handle.
            Some(server) => {
                let (tools, status) = reconnect_server(server).await;
                entry.update(tools, status);
            }
            // Failed earlier (no live handle): try a fresh connect.
            None => *entry = connect_entry(name.to_string(), &config, &self.security).await,
        }
        if let Some(server) = &entry.server {
            self.attach_notifications(name, server).await;
        }
        self.publish(&entries);
        Ok(())
    }

    /// Re-discover one server's tools over its existing connection, falling
    /// back to a reset+reconnect only if the live request fails. This is what a
    /// tools, resources or prompts list-change notification drives.
    pub async fn refresh_catalog(&self, name: &str) -> Result<(), String> {
        let mut entries = self.entries.lock().await;
        let Some(config) = self
            .configs
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(name)
            .cloned()
        else {
            return Err(format!("MCP server '{name}' is not configured."));
        };
        let Some(entry) = entries.iter_mut().find(|e| e.name == name) else {
            return Err(format!("MCP server '{name}' is not configured."));
        };
        if entry.status == McpServerState::Disabled {
            return Ok(());
        }
        match &entry.server {
            Some(server) => {
                let (mut tools, mut status) = refresh_server_tools(server).await;
                if matches!(status, McpServerState::Failed(_)) {
                    // The existing connection is unusable; recover once with a
                    // fresh one rather than leaving the server permanently
                    // degraded until the periodic refresh.
                    (tools, status) = reconnect_server(server).await;
                }
                entry.update(tools, status);
            }
            None => *entry = connect_entry(name.to_string(), &config, &self.security).await,
        }
        if let Some(server) = &entry.server {
            self.attach_notifications(name, server).await;
        }
        self.publish(&entries);
        Ok(())
    }

    /// Apply a new set of `[mcp.*]` configs to a live runtime — the
    /// config-time hot-reload primitive. Diffs `new_configs`
    /// against the currently-configured set and applies the smallest change:
    ///
    /// - **Removed** (in current, not in new): disconnect + drop the entry +
    ///   `sink.remove` (its tools leave the agent).
    /// - **Added** (in new, not in current): connect + publish.
    /// - **Changed** (same name, different config): treat as remove + add —
    ///   the old handle is dropped and a fresh connection is made with the new
    ///   command/env. Changing only `enabled` follows the same path (an
    ///   enabling/disabling of a live server is itself a connect/disconnect).
    /// - **Unchanged** (same name, equal config): left untouched — including
    ///   its current connection status. This keeps a healthy server connected
    ///   across an unrelated config edit.
    ///
    /// Returns a report of what changed so the caller (`/reload`) can surface
    /// it. The replacement is atomic from a config-read perspective (the
    /// `configs` map is swapped under one write lock). Network I/O runs without the config lock,
    /// serialized with other mutations by the entries lock.
    pub async fn reconfigure(
        &self,
        new_configs: HashMap<String, McpServerConfig>,
    ) -> ReconfigureReport {
        let mut entries = self.entries.lock().await;
        // 1. Compute the diff against the current configs.
        let (removed, added_or_changed, unchanged): (
            Vec<String>,
            Vec<(String, McpServerConfig)>,
            Vec<String>,
        ) = {
            let current = self.configs.read().unwrap_or_else(|e| e.into_inner());
            let current_names: std::collections::HashSet<&String> = current.keys().collect();
            let new_names: std::collections::HashSet<&String> = new_configs.keys().collect();

            let removed: Vec<String> = current_names
                .difference(&new_names)
                .map(|n| (*n).clone())
                .collect();

            let added_or_changed: Vec<(String, McpServerConfig)> = new_configs
                .iter()
                .filter(|(name, cfg)| current.get(*name).is_none_or(|old| old != *cfg))
                .map(|(n, c)| (n.clone(), c.clone()))
                .collect();

            let unchanged: Vec<String> = new_configs
                .iter()
                .filter(|(name, cfg)| current.get(*name).is_some_and(|old| old == *cfg))
                .map(|(n, _)| n.clone())
                .collect();

            (removed, added_or_changed, unchanged)
        };

        // 2. Revoke old handles before publishing replacements. Removal
        // from the sink alone cannot affect in-flight dispatch snapshots.
        entries.retain(|entry| {
            if unchanged.contains(&entry.name) {
                return true;
            }
            if let Some(server) = &entry.server {
                server.retire();
            }
            false
        });

        // 3. Withdraw stale tools and their old connection states in the
        // same publication, before waiting for any replacement connections.
        {
            let mut statuses = self.statuses.write().unwrap_or_else(|e| e.into_inner());
            statuses.retain(|(name, _)| unchanged.contains(name));
            for name in &removed {
                self.sink.remove(&source_id(name));
            }
            for (name, config) in &added_or_changed {
                self.sink.replace(&source_id(name), Vec::new());
                statuses.push((name.clone(), McpEntry::initial_status(config.enabled)));
            }
            statuses.sort_by(|a, b| a.0.cmp(&b.0));
        }

        // 4. Connect every added/changed server concurrently.
        let connect_futures = added_or_changed
            .into_iter()
            .map(|(name, config)| async move {
                if !config.enabled {
                    McpEntry {
                        name,
                        server: None,
                        tools: Vec::new(),
                        status: McpServerState::Disabled,
                    }
                } else {
                    connect_entry(name, &config, &self.security).await
                }
            });
        let connected: Vec<McpEntry> = futures::future::join_all(connect_futures).await;

        for entry in &connected {
            if let Some(server) = &entry.server {
                self.attach_notifications(&entry.name, server).await;
            }
        }

        // Extract the per-server success report before `connected` is consumed
        // by the splice below.
        let report_connected: Vec<(String, bool)> = connected
            .iter()
            .map(|e| (e.name.clone(), e.status == McpServerState::Connected))
            .collect();

        // 5. Publish the completed config and live entries together.
        *self.configs.write().unwrap_or_else(|e| e.into_inner()) = new_configs;
        entries.extend(connected);
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        self.publish(&entries);

        ReconfigureReport {
            connected: report_connected,
            removed,
            unchanged,
        }
    }

    /// Reconnect every enabled server (the periodic catalog refresh, and the
    /// initial background connect). Disabled servers stay disabled.
    ///
    /// The reconnections run **concurrently**: each server's I/O is
    /// independent, so connecting N servers in parallel takes the slowest
    /// single timeout rather than the sum.
    pub async fn refresh_all(&self) {
        // A late background refresh must never overwrite a disable or a
        // reconfiguration. Mutate distinct entries concurrently under the
        // same lock as the other mutators. Sync status readers stay live.
        let mut entries = self.entries.lock().await;
        futures::future::join_all(entries.iter_mut().map(|entry| async move {
            if entry.status == McpServerState::Disabled {
                return;
            }
            if let Some(server) = &entry.server {
                let (tools, status) = reconnect_server(server).await;
                entry.update(tools, status);
            } else {
                let config = self
                    .configs
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .get(&entry.name)
                    .cloned();
                if let Some(config) = config {
                    *entry = connect_entry(entry.name.clone(), &config, &self.security).await;
                }
            }
            if let Some(server) = &entry.server {
                self.attach_notifications(&entry.name, server).await;
            }
        }))
        .await;
        self.publish(&entries);
    }

    /// Whether any server is configured at all (the catalog skips its loop when
    /// none are).
    pub fn is_empty(&self) -> bool {
        self.configs
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty()
    }

    /// Attach the runtime's notification policy to one server. Logging
    /// notifications go to `tracing` (never the model transcript); a
    /// list_changed notification names the server on the coalescing channel.
    async fn attach_notifications(&self, name: &str, server: &Arc<McpServer>) {
        let changes = Arc::clone(&self.changes);
        let sender = self.change_tx.clone();
        let server_name = name.to_string();
        let sink: McpNotificationSink = Arc::new(move |notification| match notification {
            McpNotification::Logging {
                level,
                logger,
                data,
            } => {
                let logger = logger.as_deref().unwrap_or("mcp");
                match level.to_ascii_lowercase().as_str() {
                    "debug" => {
                        tracing::debug!(server = %server_name, logger, %data, "MCP server log")
                    }
                    "warning" | "warn" => {
                        tracing::warn!(server = %server_name, logger, %data, "MCP server log")
                    }
                    "error" | "critical" | "alert" | "emergency" => {
                        tracing::error!(server = %server_name, logger, %data, "MCP server log")
                    }
                    _ => {
                        tracing::info!(server = %server_name, logger, %data, "MCP server log")
                    }
                }
            }
            McpNotification::ToolsListChanged
            | McpNotification::ResourcesListChanged
            | McpNotification::PromptsListChanged => {
                // One pending entry per server, even during a notification flood.
                if changes
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(server_name.clone())
                {
                    let _ = sender.try_send(());
                }
            }
            McpNotification::ResourceUpdated { .. } => {
                // Reads always fetch fresh content. Do not log private URIs.
                tracing::debug!(server = %server_name, "MCP resource updated");
            }
            McpNotification::RootsListChanged => {
                tracing::debug!(server = %server_name, "MCP roots changed");
            }
            McpNotification::Other { method, .. } => {
                tracing::trace!(server = %server_name, %method, "MCP notification");
            }
        });
        server.set_notification_sink(sink).await;
    }

    /// Spawn the worker that turns `tools/list_changed` and friends into a
    /// targeted catalog refresh on the live connection. Bursts are coalesced
    /// for 50 ms so several notifications during one edit trigger one refresh.
    ///
    /// Call once after wrapping the runtime in `Arc`. If it is never called,
    /// notifications are recorded only by `tracing`; the periodic catalog
    /// refresh remains the fallback.
    pub fn spawn_list_change_worker(self: &Arc<Self>) {
        let Some(mut receiver) = self
            .change_rx
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take()
        else {
            tracing::debug!("MCP list-change worker already spawned");
            return;
        };
        let runtime = Arc::downgrade(self);
        tokio::spawn(async move {
            while receiver.recv().await.is_some() {
                tokio::time::sleep(Duration::from_millis(50)).await;
                let Some(runtime) = runtime.upgrade() else {
                    return;
                };
                let pending =
                    std::mem::take(&mut *runtime.changes.lock().unwrap_or_else(|e| e.into_inner()));
                for name in pending {
                    match runtime.refresh_catalog(&name).await {
                        Ok(()) => {
                            tracing::info!(server = %name, "MCP catalog refreshed after list_changed");
                        }
                        Err(error) => {
                            tracing::warn!(server = %name, %error, "MCP list_changed refresh failed");
                        }
                    }
                }
            }
        });
    }

    /// Publish complete per-server tool snapshots and rebuild the synchronous
    /// status table. Called after every mutation.
    fn publish(&self, entries: &[McpEntry]) {
        let mut statuses = self.statuses.write().unwrap_or_else(|e| e.into_inner());
        for entry in entries {
            self.sink
                .replace(&source_id(&entry.name), entry.tools.clone());
        }
        *statuses = entries.iter().map(|e| (e.name.clone(), e.status)).collect();
    }
}

impl Drop for McpRuntime {
    fn drop(&mut self) {
        for entry in self.entries.get_mut() {
            if let Some(server) = &entry.server {
                server.retire();
            }
        }
        for name in self
            .configs
            .get_mut()
            .unwrap_or_else(|e| e.into_inner())
            .keys()
        {
            self.sink.remove(&source_id(name));
        }
    }
}

fn source_id(server_name: &str) -> String {
    format!("mcp:{server_name}")
}

/// Connect one server from config, returning a fully-populated entry whether it
/// succeeds (`Connected`) or fails (`Failed`, no handle).
async fn connect_entry(
    name: String,
    config: &McpServerConfig,
    security: &Arc<WorkspaceSecurityStore>,
) -> McpEntry {
    match connect_server(&name, Arc::clone(security), config).await {
        Ok((server, tools)) => McpEntry {
            name,
            server: Some(server),
            tools,
            status: McpServerState::Connected,
        },
        Err(error) => McpEntry {
            name,
            server: None,
            tools: Vec::new(),
            status: McpServerState::Failed(error),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[derive(Default)]
    struct RecordingSink {
        sources: RwLock<BTreeMap<String, Vec<Arc<dyn Tool>>>>,
    }

    impl DynamicToolSink for RecordingSink {
        fn replace(&self, source: &str, tools: Vec<Arc<dyn Tool>>) {
            self.sources
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .insert(source.to_string(), tools);
        }

        fn remove(&self, source: &str) {
            self.sources
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .remove(source);
        }
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn catalog_only_server_retires_stale_adapters() {
        use crate::security::user_assets::{AssetSpec, UserAsset, UserAssetAxis, UserAssetLedger};
        use nuo_tool_sdk::ToolContext;
        use serde_json::json;
        let dir = tempfile::tempdir().unwrap();
        // Refuse tools/list. Negotiated catalogs must work independently of it.
        let script = r#"
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  [ -z "$id" ] && continue
  case "$line" in
    *'"method":"initialize"'*) data='{"capabilities":{"resources":{},"prompts":{}}}' ;;
    *'"method":"resources/list"'*) data='{"resources":[{"uri":"desk://a"},{"uri":"desk://b"}],"nextCursor":"two"}' ;;
    *'"method":"prompts/get"'*) data='{"messages":[{"role":"user","content":{"type":"text","text":"hello"}}]}' ;;
    *) exit 1 ;;
  esac
  printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$data"
done
"#;
        let mut config = McpServerConfig {
            command: vec!["sh".into(), "-c".into(), script.into()],
            allow_resources: vec!["desk://a".into()],
            enable_prompts: true,
            ..Default::default()
        };
        let handle =
            nuo_persistence::db::PersistenceHandle::spawn(dir.path().join("trust.db"), None);
        UserAssetLedger::for_handle(handle.clone())
            .decide(
                &UserAsset::new(UserAssetAxis::Mcp, "desk"),
                &AssetSpec::mcp(&config),
                nuo_trust::TrustEffect::Granted,
            )
            .unwrap();
        let sink = Arc::new(RecordingSink::default());
        let runtime = McpRuntime::start_background(
            HashMap::from([("desk".into(), config.clone())]),
            sink.clone(),
            Arc::new(WorkspaceSecurityStore::for_handle(handle)),
        );
        let tools = || sink.sources.read().unwrap()["mcp:desk"].clone();
        let get = |name: &str| tools().into_iter().find(|t| t.name() == name).unwrap();
        runtime.refresh_all().await;
        assert_eq!(tools().len(), 4, "{:?}", runtime.statuses_snapshot());
        let ctx = ToolContext::default();
        let list = get("mcp__desk__list_resources");
        let prompt = get("mcp__desk__get_prompt");
        let args = json!({"name":"brief"});
        let result = list.execute(&ctx, json!({})).await.unwrap();
        assert_eq!(
            result.structured_value().unwrap(),
            &json!({"resources":[{"uri":"desk://a"}],"nextCursor":"two"})
        );
        assert!(
            prompt
                .execute(&ctx, args.clone())
                .await
                .unwrap()
                .to_text()
                .contains("hello")
        );

        config.enable_prompts = false;
        config.deny_tools = vec!["read_resource".into()];
        config.allow_resources = vec!["desk://b".into()];
        let configs = HashMap::from([("desk".into(), config)]);
        runtime.reconfigure(configs.clone()).await;
        assert_eq!(tools().len(), 1, "{:?}", runtime.statuses_snapshot());
        assert!(prompt.execute(&ctx, args).await.is_err());
        assert!(list.execute(&ctx, json!({})).await.is_err());
        let updated = get("mcp__desk__list_resources");
        let result = updated.execute(&ctx, json!({})).await.unwrap();
        assert_eq!(
            result.structured_value().unwrap()["resources"],
            json!([{"uri":"desk://b"}])
        );

        tokio::join!(runtime.refresh_all(), async {
            runtime.set_enabled("desk", false).await.unwrap();
        });
        assert!(tools().is_empty());
        assert!(updated.execute(&ctx, json!({})).await.is_err());
        runtime.set_enabled("desk", true).await.unwrap();
        let enabled = get("mcp__desk__list_resources");
        runtime.reconfigure(HashMap::new()).await;
        assert!(enabled.execute(&ctx, json!({})).await.is_err());
        runtime.reconfigure(configs).await;
        let last = get("mcp__desk__list_resources");
        drop(runtime);
        assert!(last.execute(&ctx, json!({})).await.is_err());
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn disabled_server_rechecks_admission_and_discards_private_peer_failures() {
        use super::super::McpConnectionFailure;
        use crate::security::user_assets::{AssetSpec, UserAsset, UserAssetAxis, UserAssetLedger};
        use nuo_trust::TrustEffect;

        let dir = tempfile::tempdir().unwrap();
        let failure = dir.path().join("fail");
        let script = r#"
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  [ -z "$id" ] && continue
  case "$line" in
    *'"method":"initialize"'*) data='"result":{"capabilities":{"tools":{}}}' ;;
    *'"method":"tools/list"'*)
      if [ -f "$1" ]; then
        data='"error":{"code":-32603,"message":"https://private.test/?token=secret"}'
      else
        data='"result":{"tools":[{"name":"lookup"}]}'
      fi ;;
    *) exit 1 ;;
  esac
  printf '{"jsonrpc":"2.0","id":%s,%s}\n' "$id" "$data"
done
"#;
        let config = McpServerConfig {
            command: vec![
                "sh".into(),
                "-c".into(),
                script.into(),
                "desk".into(),
                failure.display().to_string(),
            ],
            enabled: false,
            ..Default::default()
        };
        let handle =
            nuo_persistence::db::PersistenceHandle::spawn(dir.path().join("trust.db"), None);
        let ledger = UserAssetLedger::for_handle(handle.clone());
        let decide = |effect| {
            ledger
                .decide(
                    &UserAsset::new(UserAssetAxis::Mcp, "desk"),
                    &AssetSpec::mcp(&config),
                    effect,
                )
                .unwrap()
        };
        let sink = Arc::new(RecordingSink::default());
        let runtime = McpRuntime::start_background(
            HashMap::from([("desk".into(), config.clone())]),
            sink.clone(),
            Arc::new(WorkspaceSecurityStore::for_handle(handle)),
        );
        let check = |expected, count| {
            runtime.with_statuses(|statuses| {
                assert_eq!(statuses, &[("desk".to_string(), expected)]);
                assert_eq!(sink.sources.read().unwrap()["mcp:desk"].len(), count);
            })
        };
        runtime.reconnect("desk").await.unwrap();
        check(McpServerState::Disabled, 0);
        runtime.set_enabled("desk", true).await.unwrap();
        check(
            McpServerState::Failed(McpConnectionFailure::TrustRequired),
            0,
        );
        decide(TrustEffect::Granted);
        runtime.set_enabled("desk", true).await.unwrap();
        check(McpServerState::Connected, 1);
        let old = runtime.entries.lock().await[0].server.clone().unwrap();
        decide(TrustEffect::Denied);
        runtime.reconnect("desk").await.unwrap();
        check(
            McpServerState::Failed(McpConnectionFailure::TrustRequired),
            0,
        );
        assert!(old.is_retired());

        decide(TrustEffect::Granted);
        std::fs::write(&failure, "").unwrap();
        runtime.set_enabled("desk", true).await.unwrap();
        check(McpServerState::Failed(McpConnectionFailure::Unavailable), 0);
        std::fs::remove_file(failure).unwrap();
        runtime.reconnect("desk").await.unwrap();
        check(McpServerState::Connected, 1);
        // Server toggles are live-only. A config reload with no changes
        // preserves the live override, leaving the original config intact.
        runtime
            .reconfigure(HashMap::from([("desk".into(), config)]))
            .await;
        check(McpServerState::Connected, 1);
        assert!(!runtime.configs.read().unwrap()["desk"].enabled);
    }

    #[test]
    fn runtime_publishes_and_removes_per_server_sources() {
        let sink = Arc::new(RecordingSink::default());
        let mut configs = HashMap::new();
        configs.insert(
            "filesystem".to_string(),
            McpServerConfig {
                enabled: false,
                ..McpServerConfig::default()
            },
        );

        let runtime = McpRuntime::start_background(
            configs,
            sink.clone(),
            Arc::new(WorkspaceSecurityStore::for_handle(
                crate::test_support::database(),
            )),
        );
        assert!(
            sink.sources
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .contains_key("mcp:filesystem")
        );

        drop(runtime);
        assert!(
            sink.sources
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .is_empty()
        );
    }

    // reconfigure
    //
    // These tests use `enabled: false` servers so no real subprocess is
    // spawned: a disabled server resolves to a `Disabled` entry with no live
    // handle, which is exactly what we need to assert diff behaviour without
    // flaky network/process I/O.

    fn disabled_config() -> McpServerConfig {
        McpServerConfig {
            enabled: false,
            ..McpServerConfig::default()
        }
    }

    fn names_in_sink(sink: &RecordingSink) -> Vec<String> {
        let mut names: Vec<String> = sink
            .sources
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .keys()
            .cloned()
            .collect();
        names.sort();
        names
    }

    #[tokio::test]
    async fn reconfigure_adds_a_new_server() {
        let sink = Arc::new(RecordingSink::default());
        let runtime = McpRuntime::start_background(
            HashMap::new(),
            sink.clone(),
            Arc::new(WorkspaceSecurityStore::for_handle(
                crate::test_support::database(),
            )),
        );

        let mut next = HashMap::new();
        next.insert("new".to_string(), disabled_config());
        let report = runtime.reconfigure(next).await;

        assert_eq!(report.connected.len(), 1, "new server reported");
        assert!(report.removed.is_empty());
        assert!(report.unchanged.is_empty());
        assert_eq!(names_in_sink(&sink), vec!["mcp:new"]);
    }

    #[tokio::test]
    async fn reconfigure_removes_a_server() {
        let sink = Arc::new(RecordingSink::default());
        let mut configs = HashMap::new();
        configs.insert("gone".to_string(), disabled_config());
        let runtime = McpRuntime::start_background(
            configs,
            sink.clone(),
            Arc::new(WorkspaceSecurityStore::for_handle(
                crate::test_support::database(),
            )),
        );
        assert_eq!(names_in_sink(&sink), vec!["mcp:gone"]);

        let report = runtime.reconfigure(HashMap::new()).await;
        assert_eq!(report.removed, vec!["gone"]);
        assert!(
            sink.sources.read().unwrap().is_empty(),
            "removed server's source cleared"
        );
        assert!(runtime.statuses_snapshot().is_empty());
    }

    #[tokio::test]
    async fn reconfigure_unchanged_leaves_entries_alone() {
        let sink = Arc::new(RecordingSink::default());
        let mut configs = HashMap::new();
        configs.insert("keep".to_string(), disabled_config());
        let runtime = McpRuntime::start_background(
            configs.clone(),
            sink.clone(),
            Arc::new(WorkspaceSecurityStore::for_handle(
                crate::test_support::database(),
            )),
        );

        // Identical config re-applied.
        let report = runtime.reconfigure(configs).await;
        assert_eq!(report.unchanged, vec!["keep"]);
        assert!(report.connected.is_empty());
        assert!(report.removed.is_empty());
        // Source still present, untouched.
        assert_eq!(names_in_sink(&sink), vec!["mcp:keep"]);
    }

    #[tokio::test]
    async fn reconfigure_changed_server_swaps_entry() {
        let sink = Arc::new(RecordingSink::default());
        let mut configs = HashMap::new();
        configs.insert(
            "svc".to_string(),
            McpServerConfig {
                command: vec!["old".into()],
                enabled: false,
                ..McpServerConfig::default()
            },
        );
        let runtime = McpRuntime::start_background(
            configs,
            sink.clone(),
            Arc::new(WorkspaceSecurityStore::for_handle(
                crate::test_support::database(),
            )),
        );

        // Same name, different command → treated as changed (remove + add).
        let mut next = HashMap::new();
        next.insert(
            "svc".to_string(),
            McpServerConfig {
                command: vec!["new".into()],
                enabled: false,
                ..McpServerConfig::default()
            },
        );
        let report = runtime.reconfigure(next).await;

        assert_eq!(report.connected.len(), 1, "changed server re-added");
        assert!(report.removed.is_empty(), "name still present, not removed");
        assert!(
            report.unchanged.is_empty(),
            "config differed, not unchanged"
        );
        // The new config is now the source of truth for re-enable.
        let stored = runtime.configs.read().unwrap().get("svc").cloned().unwrap();
        assert_eq!(stored.command, vec!["new".to_string()]);
    }
}
