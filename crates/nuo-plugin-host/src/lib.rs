//! Server plugin discovery, admission, execution and lifecycle.
//! - [`provider_plugins`] / [`roles`]: package discovery, digest, and Admission
//! - [`provider`]: provider plugin spec sync, OAuth registration, catalog /
//!   usage hooks, and the data-plane WASM pipeline
//! - [`role`]: role package admission/confinement helpers
//! - [`lifecycle`]: validate, pack, install, uninstall, approve, revoke, reload
//! - [`author`]: scaffold and offline-test plugin packages
//! - [`tool`]: mount and execute installed native stdio Tool Plugins
//!
//! Plugin package formats and hook payload schemas are owned by
//! `nuo-protocol` / `nuo-provider-sdk`; the provider WASM sandbox lives in
//! `wasm`.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic))]

pub mod app;
pub mod author;
pub mod lifecycle;
mod metadata;
pub mod provider;
pub mod role;
pub mod tool;
mod wasm;

pub mod provider_plugins;
pub mod roles;
