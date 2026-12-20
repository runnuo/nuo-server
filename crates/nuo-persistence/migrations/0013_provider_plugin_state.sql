-- Host-owned, plugin-scoped conversation state.
--
-- A provider surface that must remember something across turns (a gateway's
-- session id, a per-round request ledger, a sticky route token) keeps it here
-- rather than in a core table shaped after one vendor. The scope columns are the
-- three facts only the host knows: which plugin, which connection, which
-- conversation. Keys and values are opaque strings owned by the plugin.
CREATE TABLE provider_plugin_state (
    provider_id TEXT NOT NULL,
    connection  TEXT NOT NULL,
    thread      TEXT NOT NULL,
    key         TEXT NOT NULL,
    value       TEXT NOT NULL,
    updated_at  INTEGER NOT NULL,
    PRIMARY KEY (provider_id, connection, thread, key)
) WITHOUT ROWID;

-- Retention sweeps prune by age across every scope.
CREATE INDEX idx_provider_plugin_state_updated ON provider_plugin_state(updated_at);
