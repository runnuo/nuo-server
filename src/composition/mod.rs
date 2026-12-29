//! Composition root: the only modules allowed to construct providers, tools,
//! stores, and the per-session driver.

pub mod agent_setup;
pub mod bootstrap;
pub(crate) mod bundle_receipts;
pub mod credentials_host;
pub mod kernel_host;
pub mod provider_baselines;
pub mod provider_registry;

pub(crate) mod plugin_config;
pub(crate) mod retrieval;
pub mod role_plugins;
pub mod skills_host;
pub mod startup;
pub mod thread_actions;
pub(crate) mod workflow_tool;
