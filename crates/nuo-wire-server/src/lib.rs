//! Wire listeners, authentication, discovery and connection management.
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic))]

pub mod auth;
pub mod conn_table;
pub mod health_http;
pub mod serve_discovery;
pub mod tcp;
pub mod wire_channel;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServeExpose {
    Local,
    Public,
}

#[cfg(test)]
mod tests;
