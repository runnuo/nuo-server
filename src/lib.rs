//! Application composition and per-session execution for the Nuo daemon.
#![cfg_attr(
    test,
    allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, unsafe_code)
)]

pub mod acp;
pub mod composition;
mod computer;
pub mod daemon;
pub mod handlers;
pub mod hosting;
pub mod integrations;
pub mod jobs;
mod media;
pub mod memory;
pub mod providers;
pub mod schedules;
pub mod security;
pub mod storage;
#[cfg(test)]
mod test_support;
pub mod transport;
mod voice;
pub mod workflows;
pub mod workspace;

/// Authoritative runtime configuration shared across all hosted sessions.
pub type SharedConfig = std::sync::Arc<tokio::sync::RwLock<nuo_persistence::config::Config>>;
/// Authoritative model recency telemetry shared across all hosted sessions.
pub type SharedProviderState = std::sync::Arc<tokio::sync::RwLock<providers::ProviderState>>;
