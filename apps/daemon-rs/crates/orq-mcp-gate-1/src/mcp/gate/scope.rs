//! Port of apps/daemon/src/mcp/gate/scope.ts
//!
//! The facts the gate judges (unified MCP design 2026-10-15 §5.1, §5.2, §5.4), read through [`DaemonApi`] only: the class of every
//! target project (own / same workspace / other workspace), path classification (inside a project, else denied), own children
//! (lineage parent = caller and `agent_created`), the workflow-owned trait (owner + lineage walk), and the project union a
//! workflow's scope is (§4.1, D-25).
use crate::mcp::gate::policy::{GateFacts, GateTarget, GateWorkspaceTarget, TargetClass};
use indexmap::IndexSet;
use orq_api_5::api_pkg::{SessionOwner, SessionSummary};
use orq_api_agent_chat_13::api_pkg::agent_chat::{ThreadLineage, ThreadLineageRelation};
use orq_contracts_1::mcp::daemon_api_contract::DaemonApi;
use orq_mcp_1::mcp::errors::ToolError;
use orq_mcp_1::mcp::result::{MAX_ECHO_CHARS, clip_text};
use orq_mcp_2::mcp::addressing::{AddressingRoots, CanonicalProject, PathClass, canonical_project, classify_path, classify_target};
use orq_mcp_4::mcp::reads::list_sessions;
use orq_mcp_catalog_1::mcp::catalog::contract::{ScopeClaim, ThreadCaller};
use rt::Result;
use std::collections::{HashMap, HashSet};

/// The caller's own project, canonical, or `None` when it is bound to none.
pub async fn caller_project(api: &(impl AddressingRoots + ?Sized), caller: &ThreadCaller) -> Option<CanonicalProject> {
    if caller.project_path.is_empty() { None } else { canonical_project(api, &caller.project_path).await }
}

/// A later session of the same id wins.
fn by_id(sessions: &[SessionSummary]) -> HashMap<&str, &SessionSummary> {
    sessions.iter().map(|session| (session.id.as_str(), session)).collect()
}

/// Whether `id` is the caller's own child: lineage parent = the caller AND `agent_created` (§13 c).
fn is_own_child(caller_id: &str, sessions: &HashMap<&str, &SessionSummary>, id: &str) -> bool {
    let lineage = sessions.get(id).and_then(|session| session.lineage.as_ref());
    lineage.is_some_and(|lineage| lineage.parent_thread_id == caller_id && lineage.agent_created)
}

/// `[...new Set(values ?? [])]`.
fn unique(values: Option<&Vec<String>>) -> IndexSet<&String> {
    values.into_iter().flatten().collect()
}

/// Everything `gate` needs beyond the caller and the claim. A project the claim names that is no project under the workspaces
/// root is a `PROJECT_NOT_FOUND` `ToolError` (never confirmed to exist).
pub async fn gate_facts(api: &dyn DaemonApi, caller: &ThreadCaller, scope: &ScopeClaim) -> Result<GateFacts> {
    let paths = scope.paths.as_deref().unwrap_or_default();
    let pending = scope.pending_projects.as_deref().unwrap_or_default();
    // Read only when something is to be classified (most calls claim no project at all).
    let needs_own = !scope.projects.is_empty() || !paths.is_empty() || !pending.is_empty();
    let own = if needs_own { caller_project(api, caller).await } else { None };
    let mut targets: Vec<GateTarget> = Vec::new();
    let mut add = |project: CanonicalProject| {
        if !targets.iter().any(|target| target.project == project.canonical) {
            let class = classify_target(own.as_ref(), &project);
            targets.push(GateTarget { project: project.canonical, workspace: project.workspace, class });
        }
    };
    for path in &scope.projects {
        let Some(project) = canonical_project(api, path).await else {
            let shown = clip_text(path, MAX_ECHO_CHARS);
            return Err(ToolError::new("PROJECT_NOT_FOUND", format!("No project at \"{shown}\". Use list_projects.")).into());
        };
        add(project);
    }
    let mut denied_paths = Vec::new();
    for path in paths {
        match classify_path(api, path, &caller.cwd).await {
            PathClass::Outside { .. } => denied_paths.push(path.clone()),
            PathClass::Project { project, .. } => add(project),
        }
    }
    let pending_class = |workspace: &str| match &own {
        Some(own) if own.workspace == workspace => TargetClass::SameWorkspace,
        _ => TargetClass::OtherWorkspace,
    };
    let pending_targets =
        pending.iter().map(|pending| GateWorkspaceTarget { workspace: pending.workspace.clone(), class: pending_class(&pending.workspace) }).collect();
    // Workspace-level data: the caller's own workspace (it has a project there), else another.
    let workspace_class = |workspace: &str| {
        let own = !caller.project_path.is_empty() && !caller.workspace.is_empty() && workspace == caller.workspace;
        if own { TargetClass::Own } else { TargetClass::OtherWorkspace }
    };
    let workspace_targets = unique(scope.workspaces.as_ref())
        .into_iter()
        .map(|workspace| GateWorkspaceTarget { workspace: workspace.clone(), class: workspace_class(workspace) })
        .collect();
    let mut not_own_children = Vec::new();
    if scope.own_children_only.is_some() {
        // Self is judged by `scope.self_`, never as a child of itself.
        let others: Vec<_> = scope.sessions.iter().filter(|id| **id != caller.thread_id).collect();
        if !others.is_empty() {
            let sessions = list_sessions(api, None).await?;
            let sessions = by_id(&sessions);
            not_own_children = others.into_iter().filter(|id| !is_own_child(&caller.thread_id, &sessions, id)).cloned().collect();
        }
    }
    let unknown_targets = unique(scope.unknown_projects.as_ref()).into_iter().cloned().collect();
    Ok(GateFacts { targets, pending_targets, unknown_targets, workspace_targets, denied_paths, not_own_children })
}

/// The deepest lineage walk (well past the agent-depth cap; a cycle stops at the first repeat).
const MAX_LINEAGE_WALK: usize = 64;

/// Whether an agent (maybe a workflow's) may have made this lineage link: `agent_created`, or any `delegate` / `opened` link: legacy
/// delegates carry no flag, and only an agent delegates or opens a chat as a child. Only a `fork` without `agent_created` is the
/// user's (a GUI fork).
fn is_agent_made_link(lineage: &ThreadLineage) -> bool {
    lineage.agent_created || lineage.relation != ThreadLineageRelation::Fork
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
    let sessions = by_id(sessions);
    let mut seen = HashSet::new();
    let mut id = thread_id;
    let mut agent_made_link = true;
    for _ in 0..MAX_LINEAGE_WALK {
        // A lineage cycle is no lineage the daemon writes: fail closed.
        if !seen.insert(id) {
            return true;
        }
        let Some(session) = sessions.get(id) else { return agent_made_link };
        if matches!(session.owner, Some(SessionOwner::Workflow(_))) {
            return true;
        }
        let Some(lineage) = &session.lineage else { return false };
        if lineage.workflow_owned {
            return true;
        }
        agent_made_link = is_agent_made_link(lineage);
        id = &lineage.parent_thread_id;
    }
    // A chain this deep is no lineage the daemon writes: fail closed.
    true
}

#[cfg(test)]
#[path = "scope_test.rs"]
mod scope_test;
