//! Deterministic workflow execution for WASM, pipeline and parallel packages.
//!
//! The runtime validates each action and verifies `StructuredReport` results.
//! Interactive sessions can use `run_workflow` for workflows enabled in
//! `[collaboration].workflows` without creating a background schedule.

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
