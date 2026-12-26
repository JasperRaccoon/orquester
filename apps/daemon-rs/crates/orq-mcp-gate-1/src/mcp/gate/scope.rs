//! Port of apps/daemon/src/mcp/gate/scope.ts
//!
//! The facts the gate judges (unified MCP design 2026-10-15 §5.1, §5.2, §5.4), read through [`DaemonApi`] only: the class of every
//! target project (own / same workspace / other workspace), path classification (inside a project, else denied), own children
//! (lineage parent = caller and `agent_created`), the workflow-owned trait (owner + lineage walk), and the project union a
//! workflow's scope is (§4.1, D-25).
use crate::mcp::gate::policy::GateFacts;
use orq_api_5::api_pkg::SessionSummary;
use orq_contracts_1::mcp::daemon_api_contract::DaemonApi;
use orq_mcp_2::mcp::addressing::{AddressingRoots, CanonicalProject};
use orq_mcp_catalog_1::mcp::catalog::contract::{ScopeClaim, ThreadCaller};
use rt::Result;

/// The caller's own project, canonical, or `None` when it is bound to none.
pub async fn caller_project(api: &(impl AddressingRoots + ?Sized), caller: &ThreadCaller) -> Option<CanonicalProject> {
    let _ = (api.fs_root(), caller);
    todo!()
}

/// Everything `gate` needs beyond the caller and the claim. A project the claim names that is no project under the workspaces
/// root is a `PROJECT_NOT_FOUND` `ToolError` (never confirmed to exist).
pub async fn gate_facts(api: &dyn DaemonApi, caller: &ThreadCaller, scope: &ScopeClaim) -> Result<GateFacts> {
    let _ = (api, caller, scope);
    todo!()
}

/// Whether a thread is workflow-owned (§5.4): its tab, or any lineage ancestor's, has `owner.kind === "workflow"`. The walk follows
/// open tabs' `lineage.parent_thread_id`.
///
/// The inheritable marker comes first: a lineage stamped `workflow_owned: true` at creation (its creator was owned, or carried the
/// marker) is owned without walking further: it survives the creator's tab closing. Its absence proves nothing (older records),
/// so the walk still runs.
///
/// A closed ancestor's owner is unknowable (it lived on its tab record only). The walk then fails CLOSED (owned) behind any link an
/// agent may have made (`agent_created`, or relation `delegate` / `opened`) and stops as not owned only behind a `fork` without
/// `agent_created` (a GUI fork: a person made it and is watching it). A thread with no tab (the caller itself unknown) is treated
/// as owned.
pub fn is_workflow_owned(sessions: &[SessionSummary], thread_id: &str) -> bool {
    let _ = (sessions, thread_id);
    todo!()
}
