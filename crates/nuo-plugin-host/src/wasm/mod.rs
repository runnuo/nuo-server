//! Pure-Rust `wasmi` sandbox for Provider Plugin WASM hooks (`nuo_provider_abi_v1`).
//!
//! Owns the interpreter configuration, fuel/memory/time bounds, guest memory
//! access, and host imports (HTTP egress, state, env, logging, time, randomness).

pub(crate) mod http_host;
pub mod provider;

pub use provider::{
    CompiledWasmProvider, ProviderSandboxPolicy, ProviderStateBinding, WasmProviderSession,
    WasmReshapedEnvelope, WasmSignedRequest, WasmTransformedFrame, compile_provider_plugin,
};

use thiserror::Error;

/// Errors raised while compiling or executing a WASM plugin module.
#[derive(Debug, Error)]
pub enum WasmPluginError {
    #[error("missing preloaded wasm module bytes for '{0}'")]
    MissingModuleBytes(String),
    #[error("failed to compile wasm module: {0}")]
    Compile(String),
    #[error("failed to instantiate wasm module: {0}")]
    Instantiate(String),
    #[error("missing required wasm export '{0}'")]
    MissingExport(&'static str),
    #[error("wasm execution cancelled")]
    Cancelled,
    #[error("wasm execution timed out")]
    Timeout,
    #[error("wasm execution trapped: {0}")]
    Trap(String),
    #[error("wasm guest memory violation: {0}")]
    Memory(String),
    #[error("invalid wasm output envelope: {0}")]
    InvalidOutput(String),
    #[error("{0}")]
    ToolReportedError(String),
}
