//! Standalone deterministic workflow runtime (`WASM`, `pipeline`, `parallel`)
//! decoupled from background scheduling.
//!
//! - [`attestation`]: host-side anti-forgery verification for `StructuredReport`
//! - [`runner`]: single-cycle [`WorkflowRunner`] and shared action validation
//! - [`tool`]: interactive [`RunWorkflowTool`] (`run_workflow`) gated by
//!   `[collaboration].workflows`

pub(crate) mod attestation;
pub(crate) mod runner;
pub(crate) mod tool;

pub(crate) use runner::{
    WorkflowExecutor, WorkflowHumanPrompt, WorkflowTask, WorkflowTaskOutcome, WorkflowToolCall,
    map_read_status, validate_action,
};
pub(crate) use tool::{
    AuthorizedWorkflow, RoleRevalidator, RunWorkflowTool, resolve_workflow_grants,
};

#[cfg(test)]
mod tests;
