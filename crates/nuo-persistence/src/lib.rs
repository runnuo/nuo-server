//! Internal local storage engine for the Nuo runtime stack.
//!
//! This is a **runtime-internal implementation crate** of `nuo-server`,
//! not a public frontend library. Frontends (`nuo-cli`, `nuo-desktop`) speak to
//! `nuo-server` via `nuo-protocol` and never depend on this crate.
//!
//! It owns the single-user local workstation durable state: config loading and
//! validation, the SQLite single-writer actor and schema migrations, CAS blob
//! storage, role snapshots, trust records, credentials, connections, and usage
//! telemetry. It remains a separate internal crate for compile-time isolation
//! (`libsqlite3-sys`) and strict DAG enforcement (storage never imports `nuo-agent`
//! or `nuo-server`).

// Unit tests assert by panicking: a failed `unwrap`/`expect`/`panic!` *is* the
// test result. `cfg_attr(test, ..)` scopes that exemption to the test build only,
// so the shipped graph stays under the workspace `deny` for these lints.
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic))]

pub mod blobs;
pub mod cache;
pub mod config;
pub mod config_check;
pub mod connection_usage;
pub mod connections;
pub mod db;
pub(crate) mod forensics;
pub(crate) mod fs_privacy;
pub(crate) mod journal;
// Application filesystem infrastructure now lives in `nuo-host`; these
// re-exports keep the server-side crates' stable import paths.
pub use nuo_host::fsutil;
pub use nuo_host::lock;
pub use nuo_host::paths;

pub mod model_providers;
pub mod provider_usage;
pub mod role_memory;
pub mod route_settings;
pub mod task_ledger;
pub mod thread;
pub mod usage_stats;
pub mod workspace_effects;

pub use db::StorageMaintenanceReport;
pub use db::backup::{BackupManager, BackupMetadata, DEFAULT_BACKUP_RETENTION_LIMIT};
pub use thread::{CommitTurn, ForkTarget, ThreadSession};
